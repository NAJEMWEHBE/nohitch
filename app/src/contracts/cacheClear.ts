/**
 * Result of the desktop backend's `clear_derived_shader_cache` command
 * (`ClearCacheResult` in `src-tauri/src/lib.rs`). The command clears only the Runtime's
 * translated shader cache and never touches save data.
 */
export interface ClearCacheResult {
  cache_dir: string;
  save_dir: string;
  removed_files: number;
  skipped_files: number;
  reclaimed_bytes: number;
}

function isCount(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0;
}

export function isClearCacheResult(v: unknown): v is ClearCacheResult {
  if (!v || typeof v !== 'object') return false;
  const r = v as Record<string, unknown>;
  return (
    typeof r.cache_dir === 'string' &&
    typeof r.save_dir === 'string' &&
    isCount(r.removed_files) &&
    isCount(r.skipped_files) &&
    isCount(r.reclaimed_bytes)
  );
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} bytes`;
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** One readable sentence for the cache-clear result; always a string, whatever the payload. */
export function describeClearCacheResult(result: unknown): string {
  if (!isClearCacheResult(result)) {
    return 'The shader cache clear finished, but the Deck could not read its result.';
  }
  const skipped =
    result.skipped_files > 0 ? ` ${plural(result.skipped_files, 'other file')} left alone.` : '';
  if (result.removed_files === 0) {
    return `The shader cache had nothing to clear (${result.cache_dir}).${skipped} Save data was not touched.`;
  }
  return (
    `Removed ${plural(result.removed_files, 'shader cache file')} (${formatBytes(result.reclaimed_bytes)}) ` +
    `from ${result.cache_dir}.${skipped} Save data was not touched; the Runtime rebuilds shaders on the next launch.`
  );
}
