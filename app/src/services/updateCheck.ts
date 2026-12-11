/**
 * Manual, opt-in update check for the NoHitch Control Deck.
 *
 * Privacy contract:
 * - Nothing in this module runs on import or on app start. The only network
 *   call is `checkForUpdates()`, which the UI calls when the user clicks
 *   "Check Updates".
 * - The request is one anonymous GET to the public GitHub Releases API with
 *   no custom headers, no body, no cookies and no referrer.
 * - Every URL handed back to the UI must live under the NoHitch releases page.
 */

export const CURRENT_APP_VERSION = '1.0.2';
export const RELEASES_API_URL = 'https://api.github.com/repos/NAJEMWEHBE/nohitch/releases/latest';
export const RELEASES_PAGE_URL = 'https://github.com/NAJEMWEHBE/nohitch/releases/latest';
export const RELEASE_URL_PREFIX = 'https://github.com/NAJEMWEHBE/nohitch/releases/';
export const UPDATE_CHECK_TIMEOUT_MS = 5000;

export interface ReleaseAsset {
  name: string;
  url: string;
  sizeBytes: number;
}

export interface LatestRelease {
  tag: string;
  version: string;
  releaseUrl: string;
  assets: ReleaseAsset[];
}

export type ParsedRelease = { ok: true; release: LatestRelease } | { ok: false; reason: string };

export type UpdateCheckResult =
  | { status: 'up-to-date'; currentVersion: string; latestVersion: string }
  | {
      status: 'update-available';
      currentVersion: string;
      latestVersion: string;
      tag: string;
      releaseUrl: string;
      assets: ReleaseAsset[];
    }
  | { status: 'error'; message: string };

/** The slice of `fetch` this module uses, so tests can pass a stub. */
export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface CheckOptions {
  timeoutMs?: number;
  currentVersion?: string;
}

// ---------------------------------------------------------------------------
// Semver
// ---------------------------------------------------------------------------

const SEMVER_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;

interface ParsedSemver {
  core: [number, number, number];
  pre: string[];
}

function parseSemver(raw: string): ParsedSemver | null {
  const cleaned = raw.trim().replace(/^[vV]/, '');
  const match = SEMVER_RE.exec(cleaned);
  if (!match) return null;
  return {
    core: [Number(match[1]), Number(match[2]), Number(match[3])],
    pre: match[4] ? match[4].split('.') : [],
  };
}

/** Normalises `v1.2.3` / ` 1.2.3 ` to `1.2.3`; returns null if not semver. */
export function normalizeVersion(raw: string): string | null {
  return parseSemver(raw) ? raw.trim().replace(/^[vV]/, '').split('+')[0] : null;
}

function sign(n: number): -1 | 0 | 1 {
  return n < 0 ? -1 : n > 0 ? 1 : 0;
}

function comparePreIdentifiers(a: string[], b: string[]): -1 | 0 | 1 {
  // A version without a pre-release outranks one with it.
  if (a.length === 0 || b.length === 0) return sign(b.length - a.length);
  for (let i = 0; i < Math.max(a.length, b.length); i += 1) {
    if (i >= a.length) return -1;
    if (i >= b.length) return 1;
    const x = a[i];
    const y = b[i];
    const xNum = /^\d+$/.test(x);
    const yNum = /^\d+$/.test(y);
    if (xNum && yNum) {
      const diff = sign(Number(x) - Number(y));
      if (diff !== 0) return diff;
    } else if (xNum !== yNum) {
      return xNum ? -1 : 1; // numeric identifiers rank lower
    } else if (x !== y) {
      return x < y ? -1 : 1;
    }
  }
  return 0;
}

/**
 * Compares two semver strings (a leading `v` is allowed).
 * Returns -1 if a < b, 0 if equal, 1 if a > b. Throws on non-semver input.
 */
export function compareSemver(a: string, b: string): -1 | 0 | 1 {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) {
    throw new TypeError(`Not a semver version: ${!pa ? JSON.stringify(a) : JSON.stringify(b)}`);
  }
  for (let i = 0; i < 3; i += 1) {
    const diff = sign(pa.core[i] - pb.core[i]);
    if (diff !== 0) return diff;
  }
  return comparePreIdentifiers(pa.pre, pb.pre);
}

// ---------------------------------------------------------------------------
// Release payload
// ---------------------------------------------------------------------------

/** True only for https://github.com/NAJEMWEHBE/nohitch/releases/... after URL normalisation. */
export function isTrustedReleaseUrl(raw: unknown): raw is string {
  if (typeof raw !== 'string' || !raw.startsWith(RELEASE_URL_PREFIX)) return false;
  try {
    const url = new URL(raw);
    return url.origin === 'https://github.com' && url.href.startsWith(RELEASE_URL_PREFIX) && !url.username && !url.password;
  } catch {
    return false;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function parseAssets(raw: unknown): ReleaseAsset[] {
  if (!Array.isArray(raw)) return [];
  const assets: ReleaseAsset[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const { name, browser_download_url: url, size } = item;
    if (typeof name !== 'string' || !name) continue;
    if (!isTrustedReleaseUrl(url) || !url.startsWith(`${RELEASE_URL_PREFIX}download/`)) continue;
    assets.push({ name, url, sizeBytes: typeof size === 'number' && Number.isFinite(size) && size >= 0 ? size : 0 });
  }
  return assets;
}

/** Validates a GitHub `releases/latest` payload. Never throws. */
export function parseLatestRelease(json: unknown): ParsedRelease {
  if (!isRecord(json)) return { ok: false, reason: 'Release data was not an object.' };
  if (json.draft === true) return { ok: false, reason: 'Latest release is a draft.' };

  const tag = json.tag_name;
  if (typeof tag !== 'string') return { ok: false, reason: 'Release has no version tag.' };
  const version = normalizeVersion(tag);
  if (!version) return { ok: false, reason: `Release tag ${JSON.stringify(tag)} is not a version.` };

  if (!isTrustedReleaseUrl(json.html_url)) {
    return { ok: false, reason: 'Release link does not point to the NoHitch releases page.' };
  }

  return {
    ok: true,
    release: { tag, version, releaseUrl: json.html_url, assets: parseAssets(json.assets) },
  };
}

// ---------------------------------------------------------------------------
// Network check (manual only)
// ---------------------------------------------------------------------------

function errorResult(message: string): UpdateCheckResult {
  return { status: 'error', message };
}

/**
 * One manual update check. Resolves with a result in every case and never
 * rejects. Call it only from an explicit user action.
 */
export async function checkForUpdates(
  fetchImpl: FetchLike | undefined = typeof fetch === 'function' ? (fetch as FetchLike) : undefined,
  options: CheckOptions = {},
): Promise<UpdateCheckResult> {
  const timeoutMs = options.timeoutMs ?? UPDATE_CHECK_TIMEOUT_MS;
  const currentVersion = normalizeVersion(options.currentVersion ?? CURRENT_APP_VERSION) ?? CURRENT_APP_VERSION;

  if (typeof fetchImpl !== 'function') {
    return errorResult('Update check is not available here.');
  }

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);

  try {
    let response: Response;
    try {
      response = await fetchImpl(RELEASES_API_URL, {
        method: 'GET',
        signal: controller.signal,
        credentials: 'omit',
        referrerPolicy: 'no-referrer',
      });
    } catch (err) {
      if (controller.signal.aborted || (err instanceof Error && err.name === 'AbortError')) {
        return errorResult('Update check timed out. You may be offline.');
      }
      return errorResult('Offline: could not reach GitHub.');
    }

    if (response.status === 403 || response.status === 429) {
      return errorResult('GitHub rate limit reached. Try again later.');
    }
    if (response.status === 404) {
      return errorResult('No published release found yet.');
    }
    if (!response.ok) {
      return errorResult(`GitHub answered with HTTP ${response.status}. Try again later.`);
    }

    let body: unknown;
    try {
      body = await response.json();
    } catch {
      if (controller.signal.aborted) return errorResult('Update check timed out. You may be offline.');
      return errorResult('Release data could not be read.');
    }

    const parsed = parseLatestRelease(body);
    if (!parsed.ok) return errorResult(parsed.reason);

    const { release } = parsed;
    if (compareSemver(release.version, currentVersion) > 0) {
      return {
        status: 'update-available',
        currentVersion,
        latestVersion: release.version,
        tag: release.tag,
        releaseUrl: release.releaseUrl,
        assets: release.assets,
      };
    }
    return { status: 'up-to-date', currentVersion, latestVersion: release.version };
  } catch {
    return errorResult('Update check failed. Try again later.');
  } finally {
    clearTimeout(timer);
  }
}
