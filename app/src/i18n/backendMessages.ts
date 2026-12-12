import { translate } from './index';
import type { LocaleCode, TranslationKey } from './types';

const EXACT_BACKEND_MESSAGES: Readonly<Record<string, TranslationKey>> = {
  'Use the full path to the title .exe.': 'backend.titlePathNotAbsolute',
  'The title must be a .exe file.': 'backend.titleNotExe',
  'Picking and launching a title works only in the NoHitch Control Deck desktop app.': 'launch.desktopOnlyPickError',
  'Launching works only in the NoHitch Control Deck desktop app.': 'backend.launchWebPreview',
  'Launching works only in the NoHitch Control Deck desktop app (this is the web preview).':
    'backend.launchWebPreviewDetail',
  "DLSS Ray Reconstruction has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides.":
    'backend.warnDlssRrUnsupported',
  "XeSS has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides.":
    'backend.warnXessUnsupported',
  'DLSS Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.':
    'backend.warnFrameGenNeedsUpscaler',
  'FSR Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.':
    'backend.warnFrameGenNeedsUpscalerFsr',
  'launcher state poisoned': 'backend.launcherStatePoisoned',
  'Preview mode — no local files were modified (the desktop app clears only the Runtime shader cache).':
    'backend.cacheClearPreview',
  'The shader cache clear finished, but the Deck could not read its result.': 'backend.cacheClearUnreadable',
  'stop the Runtime first: it reads the shader cache while it runs': 'backend.cacheClearStopRuntimeFirst',
  'refusing to clear shader cache: cache_dir is a symlink/junction': 'backend.cacheClearSymlink',
  'refusing to clear shader cache: cache_dir is not a directory': 'backend.cacheClearNotDir',
  'refusing to clear shader cache at a filesystem root or top-level folder': 'backend.cacheClearDangerousRoot',
  'refusing operation: cache_dir and save_dir point to the same directory': 'backend.cacheIsolationSameDir',
  'refusing operation: save_dir is nested inside cache_dir': 'backend.cacheIsolationSaveInCache',
  'refusing operation: cache_dir is nested inside save_dir': 'backend.cacheIsolationCacheInSave',
  'cache_dir and save_dir must be non-empty paths': 'backend.cacheIsolationNonEmpty',
  "cache_dir and save_dir must not contain '..' path segments": 'backend.cacheIsolationParentTraversal',
  'cache_dir and save_dir must be absolute paths': 'backend.cacheIsolationNotAbsolute',
  "cannot find the Runtime's folders: set LARP_CACHE_DIR and LARP_DATA_DIR": 'backend.cacheRuntimeFoldersMissing',
  'NoHitch is running inside a OneDrive folder. Cloud sync can lock shader cache files and interrupt writes — move the folder to a plain local path like C:\\Games\\NoHitch.':
    'backend.installDirOneDrive',
  'NoHitch is inside Program Files, where Windows restricts write access. Move the folder to a plain local path like C:\\Games\\NoHitch.':
    'backend.installDirProgramFiles',
  'NoHitch is inside a protected Windows system folder. Move the folder to a plain local path like C:\\Games\\NoHitch.':
    'backend.installDirWindowsSystem',
  'Overlay hotkeys cannot contain tabs or control characters.': 'backend.hotkeyControlChars',
  'Enter two keys split by a comma (toggle,cycle), for example rshift+f12,rshift+f11.': 'backend.hotkeyNeedTwoKeys',
  'Enter two keys split by a comma (for example rshift+f12,rshift+f11).': 'backend.hotkeyNeedTwoKeysShort',
  'Name the side of the modifier (rshift, lshift, rctrl, lctrl, ralt, lalt).': 'backend.hotkeyNeedModifierSide',
  'The toggle key and cycle key cannot be the same.': 'backend.hotkeyDuplicate',
};

interface BackendPattern {
  readonly regex: RegExp;
  readonly format: (locale: LocaleCode, match: RegExpMatchArray) => string;
}

// Free-text captures use `[\s\S]`, never `.`: values, paths and OS errors may hold
// U+2028/U+2029 (or a newline), which `.` does not match.
const BACKEND_PATTERNS: readonly BackendPattern[] = [
  {
    regex: /^Title not found: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.titleNotFound', { path: m[1] }),
  },
  {
    regex: /^([\s\S]+) not found next to the Control Deck \(([\s\S]+)\)\.$/,
    format: (locale, m) => translate(locale, 'backend.runtimeNotFound', { exeName: m[1], path: m[2] }),
  },
  {
    regex: /^The Runtime is already running \(process (\d+)\)\.$/,
    format: (locale, m) => translate(locale, 'backend.runtimeAlreadyRunning', { pid: m[1] }),
  },
  {
    regex: /^Present mode ([\s\S]+) is not one the Deck knows; nothing sent for it\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUnknownPresentMode', { mode: m[1] }),
  },
  {
    regex: /^Upscaler mode ([\s\S]+) is not one the Runtime takes \(native, DLSS or FSR\); LARP_UPSCALER not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUpscalerInvalid', { mode: m[1] }),
  },
  {
    regex: /^Upscaler quality ([\s\S]+) has no Runtime scale; LARP_UPSCALER_SCALE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUpscalerQualityInvalid', { quality: m[1] }),
  },
  {
    regex: /^Compile workers ([\s\S]+): the Runtime takes 1 to (\d+), held to (\d+)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnCompileWorkersHeld', { value: m[1], max: m[2], held: m[3] }),
  },
  {
    regex: /^Compile workers ([\s\S]+) is not a whole number; LARP_PIPELINE_WORKERS not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnCompileWorkersNotWhole', { value: m[1] }),
  },
  {
    regex: /^Target FPS ([\s\S]+) is not a whole number from 1 to (\d+); LARP_FRAME_RATE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnTargetFpsInvalid', { value: m[1], max: m[2] }),
  },
  {
    regex:
      /^Sub-render workers ([\s\S]+): the Runtime takes (\d+) \(the title's own, async compute on\) or (\d+) to (\d+) \(async compute off\); LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off \(set LARP_ASYNC_COMPUTE=1 to opt into async compute\)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnSubrenderWorkersInvalid', {
        value: m[1],
        built: m[2],
        next: m[3],
        max: m[4],
      }),
  },
  {
    regex: /^Pre-warm mode ([\s\S]+) is not one the Runtime takes \(smart, full or on_demand\); LARP_PREWARM_MODE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnPrewarmModeInvalid', { mode: m[1] }),
  },
  {
    regex: /^Commit reserve ([\s\S]+) GiB: the Runtime takes 1 to (\d+) GiB, held to (\d+)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnCommitReserveHeld', { value: m[1], max: m[2], held: m[3] }),
  },
  {
    regex: /^Commit reserve ([\s\S]+) is not a whole number; LARP_COMMIT_RESERVE_GB not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnCommitReserveNotWhole', { value: m[1] }),
  },
  {
    regex: /^FSR Frame Generation supports 2x only \(([\s\S]+) needs DLSS\); LARP_FRAME_GENERATION held to 2x\.$/,
    format: (locale, m) => translate(locale, 'backend.warnFsrFgMultiplierCap', { mult: m[1] }),
  },
  {
    regex: /^Frame generation multiplier ([\s\S]+) is not one the Runtime takes \(2x, 3x or 4x\); LARP_FRAME_GENERATION held to 2x\.$/,
    format: (locale, m) => translate(locale, 'backend.warnFgMultiplierInvalid', { value: m[1] }),
  },
  {
    regex: /^Window mode ([\s\S]+) is not one the Runtime takes \(borderless or windowed\); LARP_BORDERLESS not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnWindowModeInvalid', { value: m[1] }),
  },
  {
    regex: /^Output resolution ([\s\S]+) is not one the Runtime takes \(auto, 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160\); LARP_RESOLUTION not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnOutputResolutionInvalid', { value: m[1] }),
  },
  {
    regex: /^DPI awareness ([\s\S]+) is not one the Runtime takes \(off or on\); LARP_EDGE_DPI_AWARE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnDpiAwareInvalid', { value: m[1] }),
  },
  {
    regex: /^Edge scaling ([\s\S]+) is not one the Runtime takes \(stretch or none\); LARP_EDGE_SCALING not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnEdgeScalingInvalid', { value: m[1] }),
  },
  {
    regex: /^NVIDIA Reflex ([\s\S]+) is not one the Runtime takes \(off, on or boost\); LARP_REFLEX not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnReflexInvalid', { value: m[1] }),
  },
  {
    regex: /^Upscaler sharpening ([\s\S]+) is not one the Runtime takes \(off or 0\.1 to 1\.0\); LARP_SHARPENING not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnSharpeningInvalid', { value: m[1] }),
  },
  {
    regex: /^Anisotropic filtering ([\s\S]+) is not one the Runtime takes \(auto, 4, 8 or 16\); LARP_ANISOTROPY not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnAnisotropyInvalid', { value: m[1] }),
  },
  {
    regex: /^Sampler mip bias ([\s\S]+) is not one the Runtime takes \(auto, off, -0\.5, -1\.0 or -1\.5\); LARP_SAMPLER_MIP_BIAS not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnMipBiasInvalid', { value: m[1] }),
  },
  {
    regex: /^Texture detail ([\s\S]+) is not one the Runtime takes \(full, 0, 1 or 2\); LARP_TEXTURE_DETAIL not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnTextureDetailInvalid', { value: m[1] }),
  },
  {
    regex: /^DLSS preset ([\s\S]+) is not one the Runtime takes \(auto, E, F, J, K, L or M\); LARP_DLSS_PRESET not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnDlssPresetInvalid', { value: m[1] }),
  },
  {
    regex: /^VRAM alias sharing ([\s\S]+) is not one the Runtime takes \(auto, 1 or 0\); LARP_ALIAS_SHARE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnAliasShareInvalid', { value: m[1] }),
  },
  {
    regex: /^Pipeline cache cap ([\s\S]+) GiB: the Runtime takes 1 to (\d+) GiB, held to (\d+)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnPipelineCacheCapHeld', { value: m[1], max: m[2], held: m[3] }),
  },
  {
    regex: /^Pipeline cache cap ([\s\S]+) is not a whole number; LARP_PIPELINE_CACHE_CAP_GB not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnPipelineCacheCapNotWhole', { value: m[1] }),
  },
  {
    regex: /^DirectStorage cache ([\s\S]+) is not one the Runtime takes \(auto, 2, 4, 8 or 16\); LARP_DSTORAGE_CACHE_GB not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnDstorageCacheInvalid', { value: m[1] }),
  },
  {
    regex: /^CPU core placement ([\s\S]+) is not one the Runtime takes \(fast, fast-shared, title or free\); LARP_CORES not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnCpuCoresInvalid', { value: m[1] }),
  },
  {
    regex: /^Stall timeout ([\s\S]+) is not a whole number from 0 to (\d+); LARP_STALL_S not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnStallTimeoutInvalid', { value: m[1], max: m[2] }),
  },
  {
    regex: /^Overlay hotkeys "([\s\S]*)" refused \(([\s\S]+)\); LARP_OVERLAY_KEYS not sent\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnOverlayKeysRefused', {
        value: m[1],
        reason: translateBackendMessage(locale, m[2]),
      }),
  },
  {
    regex: /^(LARP_[A-Z0-9_]+) is already set on this PC, so the Runtime uses that value; the Deck's choice \(([\s\S]+)\) is not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnEnvAlreadySetOnPc', { varName: m[1], value: m[2] }),
  },
  {
    // `*`: a leading "+" (e.g. "+f12") names an empty modifier, "" is not a valid modifier.
    // `[\s\S]`: the typed text may hold U+2028/U+2029, which `.` does not match.
    regex: /^"([\s\S]*)" is not a valid modifier\.$/,
    format: (locale, m) => translate(locale, 'backend.hotkeyInvalidModifier', { modifier: m[1] }),
  },
  {
    regex: /^"([\s\S]*)" is not a recognised key\.$/,
    format: (locale, m) => translate(locale, 'backend.hotkeyInvalidKey', { key: m[1] }),
  },
  {
    regex: /^([A-Z0-9]+) is reserved for NoHitch \(F1, F9, F10\)\.$/,
    format: (locale, m) => translate(locale, 'backend.hotkeyReserved', { key: m[1] }),
  },
  {
    regex: /^Cannot find the Control Deck exe: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotFindDeckExe', { error: m[1] }),
  },
  {
    regex: /^Cannot create state folder: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotCreateStateDir', { error: m[1] }),
  },
  {
    regex: /^Cannot create launch log: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotCreateLaunchLog', { error: m[1] }),
  },
  {
    regex: /^Cannot open launch log: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotOpenLaunchLog', { error: m[1] }),
  },
  {
    regex: /^Could not set up Runtime tracking: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotSetupTracking', { error: m[1] }),
  },
  {
    regex: /^Could not start the Runtime: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotStartRuntime', { error: m[1] }),
  },
  {
    regex: /^Could not track the Runtime process: ([\s\S]+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotTrackRuntime', { error: m[1] }),
  },
  {
    regex: /^Could not open file picker: ([\s\S]+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotOpenFilePicker', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Could not read Runtime status: ([\s\S]+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotReadRuntimeStatus', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Could not stop Runtime: ([\s\S]+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotStopRuntime', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Cache clear refused: ([\s\S]+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheClearRefused', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex: /^([\s\S]+) \(the Runtime's data folder, LARP_DATA_DIR\)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheIsolationRuntimeDataSuffix', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex: /^([\s\S]+) \(the Control Deck's state folder\)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheIsolationDeckStateSuffix', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex:
      /^The shader cache had nothing to clear \(([\s\S]+?)\)\.(?: (\d+) other files? left alone\.)? Save data was not touched\.$/,
    format: (locale, m) => {
      const cacheDir = m[1];
      const skipped = m[2] ? Number(m[2]) : 0;
      if (skipped > 0) {
        const skippedText = translate(
          locale,
          skipped === 1 ? 'backend.cacheClearSkippedSingular' : 'backend.cacheClearSkippedPlural',
          { count: skipped }
        );
        return translate(locale, 'backend.cacheClearEmptyWithSkipped', { cacheDir, skippedText });
      }
      return translate(locale, 'backend.cacheClearEmpty', { cacheDir });
    },
  },
  {
    regex:
      /^Removed (\d+) shader cache files? \(([\s\S]+?)\) from ([\s\S]+?)\.(?: (\d+) other files? left alone\.)? Save data was not touched; the Runtime rebuilds shaders on the next launch\.$/,
    format: (locale, m) => {
      const removed = Number(m[1]);
      const size = m[2];
      const cacheDir = m[3];
      const skipped = m[4] ? Number(m[4]) : 0;
      const removedText = translate(
        locale,
        removed === 1 ? 'backend.cacheClearFileSingular' : 'backend.cacheClearFilePlural',
        { count: removed }
      );
      if (skipped > 0) {
        const skippedText = translate(
          locale,
          skipped === 1 ? 'backend.cacheClearSkippedSingular' : 'backend.cacheClearSkippedPlural',
          { count: skipped }
        );
        return translate(locale, 'backend.cacheClearRemovedWithSkipped', {
          removedText,
          size,
          cacheDir,
          skippedText,
        });
      }
      return translate(locale, 'backend.cacheClearRemoved', { removedText, size, cacheDir });
    },
  },
];

/**
 * Recognizes known Rust/Tauri backend alerts, launch warnings, and cache-clear
 * summaries and formats them in `locale`. Unknown raw OS/backend strings are
 * returned verbatim.
 */
export function translateBackendMessage(locale: LocaleCode, rawMessage: string): string {
  const trimmed = rawMessage.trim();
  if (!trimmed) return rawMessage;

  if (Object.hasOwn(EXACT_BACKEND_MESSAGES, trimmed)) {
    return translate(locale, EXACT_BACKEND_MESSAGES[trimmed]);
  }

  for (const pattern of BACKEND_PATTERNS) {
    const match = trimmed.match(pattern.regex);
    if (match) {
      return pattern.format(locale, match);
    }
  }

  return rawMessage;
}
