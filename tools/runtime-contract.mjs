// Where the Runtime reads and writes, for every tool in one place.
// Pure Node.js built-ins, no dependencies.
//
// Each rule here copies the Runtime's own code; change both together.
// - State folder: crates/larp-core/src/telemetry.rs `resolve_state_dir`.
// - Shader cache: crates/larp-core/src/config.rs `Config::load`/`default_dir`,
//   apps/larp/src/run.rs (`shaders`), crates/larp-hle/src/modules/d3d12x.rs
//   (`pipelines` beside it) and crates/larp-gpu/src/pipeline/blobs.rs (`blobs`).
//
// The legacy KEROSENE_STATE_DIR is not read: the Runtime never writes there,
// so a tool that followed it would look in a folder with no reports in it.

import path from 'node:path';

/** The variable that moves the state folder (telemetry.rs STATE_DIR_VAR). */
export const STATE_DIR_VAR = 'NOHITCH_STATE_DIR';

/** The variable that moves the shader cache (config.rs). */
export const CACHE_DIR_VAR = 'LARP_CACHE_DIR';

/** Free disk below this many GiB blocks; every tool uses it. */
export const DISK_BLOCK_GIB = 2;

/** Free disk below this many GiB warns (needs a fix); every tool uses it. */
export const DISK_WARN_GIB = 5;

function nonEmpty(value) {
  return typeof value === 'string' && value.length > 0 ? value : null;
}

/**
 * The state folder the Runtime writes telemetry.v1.json and stall.v1.json
 * to: NOHITCH_STATE_DIR when set and not empty, else %LOCALAPPDATA%\NoHitch,
 * else null (the Runtime writes nothing then).
 * @param {Record<string, string|undefined>} [env]
 * @returns {string|null}
 */
export function resolveStateDir(env = process.env) {
  const explicit = nonEmpty(env[STATE_DIR_VAR]);
  if (explicit) return explicit;
  const lad = nonEmpty(env.LOCALAPPDATA);
  return lad ? path.join(lad, 'NoHitch') : null;
}

/**
 * The Runtime's shader cache root: LARP_CACHE_DIR when set and not empty,
 * else %LOCALAPPDATA%\larp\cache (elsewhere $XDG_CACHE_HOME/larp/cache or
 * $HOME/.cache/larp/cache), else null.
 * @param {Record<string, string|undefined>} [env]
 * @returns {string|null}
 */
export function resolveCacheDir(env = process.env) {
  const explicit = nonEmpty(env[CACHE_DIR_VAR]);
  if (explicit) return explicit;
  const base =
    nonEmpty(env.LOCALAPPDATA) ??
    nonEmpty(env.XDG_CACHE_HOME) ??
    (nonEmpty(env.HOME) ? path.join(env.HOME, '.cache') : null);
  return base ? path.join(base, 'larp', 'cache') : null;
}

/**
 * The folders the Runtime keeps under its cache root: translated shaders
 * (`shaders`, files named by the first two hex digits of their key, then the
 * rest, no extension) and compiled pipelines (`pipelines\blobs`, same naming;
 * `blobs-<host>` or `blobs-pix` under a translation layer or a PIX capture).
 * @param {string} root
 */
export function shaderCacheLayout(root) {
  return {
    root,
    shaders: path.join(root, 'shaders'),
    pipelines: path.join(root, 'pipelines'),
    pipelineBlobs: path.join(root, 'pipelines', 'blobs'),
  };
}
