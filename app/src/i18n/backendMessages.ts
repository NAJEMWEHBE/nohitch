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
};

interface BackendPattern {
  readonly regex: RegExp;
  readonly format: (locale: LocaleCode, match: RegExpMatchArray) => string;
}

const BACKEND_PATTERNS: readonly BackendPattern[] = [
  {
    regex: /^Title not found: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.titleNotFound', { path: m[1] }),
  },
  {
    regex: /^(.+) not found next to the Control Deck \((.+)\)\.$/,
    format: (locale, m) => translate(locale, 'backend.runtimeNotFound', { exeName: m[1], path: m[2] }),
  },
  {
    regex: /^The Runtime is already running \(process (\d+)\)\.$/,
    format: (locale, m) => translate(locale, 'backend.runtimeAlreadyRunning', { pid: m[1] }),
  },
  {
    regex: /^Present mode (.+) is not one the Deck knows; nothing sent for it\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUnknownPresentMode', { mode: m[1] }),
  },
  {
    regex: /^Upscaler mode (.+) is not one the Runtime takes \(native, DLSS or FSR\); LARP_UPSCALER not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUpscalerInvalid', { mode: m[1] }),
  },
  {
    regex: /^Upscaler quality (.+) has no Runtime scale; LARP_UPSCALER_SCALE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnUpscalerQualityInvalid', { quality: m[1] }),
  },
  {
    regex: /^Compile workers (.+): the Runtime takes 1 to (\d+), held to (\d+)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnCompileWorkersHeld', { value: m[1], max: m[2], held: m[3] }),
  },
  {
    regex: /^Compile workers (.+) is not a whole number; LARP_PIPELINE_WORKERS not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnCompileWorkersNotWhole', { value: m[1] }),
  },
  {
    regex: /^Target FPS (.+) is not a whole number from 1 to (\d+); LARP_FRAME_RATE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnTargetFpsInvalid', { value: m[1], max: m[2] }),
  },
  {
    regex:
      /^Sub-render workers (.+): the Runtime takes (\d+) \(the title's own, async compute on\) or (\d+) to (\d+) \(async compute off\); LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off \(set LARP_ASYNC_COMPUTE=1 to opt into async compute\)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnSubrenderWorkersInvalid', {
        value: m[1],
        built: m[2],
        next: m[3],
        max: m[4],
      }),
  },
  {
    regex: /^Pre-warm mode (.+) is not one the Runtime takes \(smart, full or on_demand\); LARP_PREWARM_MODE not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnPrewarmModeInvalid', { mode: m[1] }),
  },
  {
    regex: /^Commit reserve (.+) GiB: the Runtime takes 1 to (\d+) GiB, held to (\d+)\.$/,
    format: (locale, m) =>
      translate(locale, 'backend.warnCommitReserveHeld', { value: m[1], max: m[2], held: m[3] }),
  },
  {
    regex: /^Commit reserve (.+) is not a whole number; LARP_COMMIT_RESERVE_GB not sent\.$/,
    format: (locale, m) => translate(locale, 'backend.warnCommitReserveNotWhole', { value: m[1] }),
  },
  {
    regex: /^Cannot find the Control Deck exe: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotFindDeckExe', { error: m[1] }),
  },
  {
    regex: /^Cannot create state folder: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotCreateStateDir', { error: m[1] }),
  },
  {
    regex: /^Cannot create launch log: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotCreateLaunchLog', { error: m[1] }),
  },
  {
    regex: /^Cannot open launch log: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotOpenLaunchLog', { error: m[1] }),
  },
  {
    regex: /^Could not set up Runtime tracking: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotSetupTracking', { error: m[1] }),
  },
  {
    regex: /^Could not start the Runtime: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotStartRuntime', { error: m[1] }),
  },
  {
    regex: /^Could not track the Runtime process: (.+)$/,
    format: (locale, m) => translate(locale, 'backend.cannotTrackRuntime', { error: m[1] }),
  },
  {
    regex: /^Could not open file picker: (.+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotOpenFilePicker', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Could not read Runtime status: (.+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotReadRuntimeStatus', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Could not stop Runtime: (.+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cannotStopRuntime', { error: translateBackendMessage(locale, m[1]) }),
  },
  {
    regex: /^Cache clear refused: (.+)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheClearRefused', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex: /^(.+) \(the Runtime's data folder, LARP_DATA_DIR\)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheIsolationRuntimeDataSuffix', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex: /^(.+) \(the Control Deck's state folder\)$/,
    format: (locale, m) =>
      translate(locale, 'backend.cacheIsolationDeckStateSuffix', {
        reason: translateBackendMessage(locale, m[1]),
      }),
  },
  {
    regex:
      /^The shader cache had nothing to clear \((.+?)\)\.(?: (\d+) other files? left alone\.)? Save data was not touched\.$/,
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
      /^Removed (\d+) shader cache files? \((.+?)\) from (.+?)\.(?: (\d+) other files? left alone\.)? Save data was not touched; the Runtime rebuilds shaders on the next launch\.$/,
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
