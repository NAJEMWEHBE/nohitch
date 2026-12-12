import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  CURRENT_APP_VERSION,
  RELEASES_API_URL,
  RELEASES_PAGE_URL,
  checkForUpdates,
  compareSemver,
  parseLatestRelease,
  type FetchLike,
} from '../src/services/updateCheck';

const RELEASE_BASE = 'https://github.com/NAJEMWEHBE/nohitch/releases';

function releaseJson(tag: string, overrides: Record<string, unknown> = {}) {
  return {
    tag_name: tag,
    html_url: `${RELEASE_BASE}/tag/${tag}`,
    draft: false,
    prerelease: false,
    assets: [
      {
        name: `NoHitch-${tag}-win-x64.zip`,
        browser_download_url: `${RELEASE_BASE}/download/${tag}/NoHitch-${tag}-win-x64.zip`,
        size: 4_200_000,
      },
    ],
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('compareSemver', () => {
  it('orders patch versions', () => {
    expect(compareSemver('1.0.0', '1.0.1')).toBe(-1);
    expect(compareSemver('1.0.1', '1.0.0')).toBe(1);
    expect(compareSemver('1.0.0', '1.0.0')).toBe(0);
  });

  it('compares numerically, not as strings', () => {
    expect(compareSemver('1.2.0', '1.10.0')).toBe(-1);
    expect(compareSemver('1.10.0', '1.9.9')).toBe(1);
    expect(compareSemver('10.0.0', '9.99.99')).toBe(1);
  });

  it('ignores a leading v or V and surrounding spaces', () => {
    expect(compareSemver('v1.0.0', '1.0.0')).toBe(0);
    expect(compareSemver('1.0.0', 'V1.0.1')).toBe(-1);
    expect(compareSemver(' v2.0.0 ', 'v1.99.0')).toBe(1);
  });

  it('ranks a pre-release below its release and ignores build metadata', () => {
    expect(compareSemver('1.1.0-beta.1', '1.1.0')).toBe(-1);
    expect(compareSemver('1.1.0-beta.2', '1.1.0-beta.10')).toBe(-1);
    expect(compareSemver('1.1.0-alpha', '1.1.0-beta')).toBe(-1);
    expect(compareSemver('1.0.0+build.7', '1.0.0')).toBe(0);
  });

  it('throws on strings that are not semver', () => {
    expect(() => compareSemver('latest', '1.0.0')).toThrow();
    expect(() => compareSemver('1.0', '1.0.0')).toThrow();
    expect(() => compareSemver('01.0.0', '1.0.0')).toThrow();
  });
});

describe('parseLatestRelease', () => {
  it('reads version, tag, release URL and downloadable assets', () => {
    const parsed = parseLatestRelease(releaseJson('v1.2.3'));
    expect(parsed).toEqual({
      ok: true,
      release: {
        tag: 'v1.2.3',
        version: '1.2.3',
        releaseUrl: `${RELEASE_BASE}/tag/v1.2.3`,
        assets: [
          {
            name: 'NoHitch-v1.2.3-win-x64.zip',
            url: `${RELEASE_BASE}/download/v1.2.3/NoHitch-v1.2.3-win-x64.zip`,
            sizeBytes: 4_200_000,
          },
        ],
      },
    });
  });

  it('rejects a release URL outside the NoHitch releases page', () => {
    for (const badUrl of [
      'https://evil.example.com/NAJEMWEHBE/nohitch/releases/tag/v9.9.9',
      'https://github.com/someone-else/nohitch/releases/tag/v9.9.9',
      'http://github.com/NAJEMWEHBE/nohitch/releases/tag/v9.9.9',
      'https://github.com/NAJEMWEHBE/nohitch/releases/../../../attacker/repo',
      'https://github.com.evil.example/NAJEMWEHBE/nohitch/releases/tag/v9.9.9',
      'javascript:alert(1)',
    ]) {
      const parsed = parseLatestRelease(releaseJson('v9.9.9', { html_url: badUrl }));
      expect(parsed.ok, badUrl).toBe(false);
    }
  });

  it('drops assets whose download URL is not a NoHitch release download', () => {
    const parsed = parseLatestRelease(
      releaseJson('v1.1.0', {
        assets: [
          { name: 'good.zip', browser_download_url: `${RELEASE_BASE}/download/v1.1.0/good.zip`, size: 10 },
          { name: 'bad.zip', browser_download_url: 'https://evil.example.com/bad.zip', size: 10 },
          { name: 'broken' },
        ],
      }),
    );
    expect(parsed.ok).toBe(true);
    if (parsed.ok) expect(parsed.release.assets.map((a) => a.name)).toEqual(['good.zip']);
  });

  it('rejects malformed payloads, bad tags and drafts', () => {
    expect(parseLatestRelease(null).ok).toBe(false);
    expect(parseLatestRelease('nope').ok).toBe(false);
    expect(parseLatestRelease({ html_url: `${RELEASE_BASE}/tag/v1.0.0` }).ok).toBe(false);
    expect(parseLatestRelease(releaseJson('nightly')).ok).toBe(false);
    expect(parseLatestRelease(releaseJson('v2.0.0', { draft: true })).ok).toBe(false);
  });
});

describe('checkForUpdates', () => {
  it('pins the app version and release URLs', () => {
    expect(CURRENT_APP_VERSION).toBe('1.2.0');
    expect(RELEASES_PAGE_URL).toBe('https://github.com/NAJEMWEHBE/nohitch/releases/latest');
    expect(RELEASES_API_URL).toBe('https://api.github.com/repos/NAJEMWEHBE/nohitch/releases/latest');
  });

  it('makes no network call when the module is imported', async () => {
    const spy = vi.fn();
    vi.stubGlobal('fetch', spy);
    vi.resetModules();
    await import('../src/services/updateCheck');
    expect(spy).not.toHaveBeenCalled();
  });

  it('sends one plain anonymous GET with no headers or credentials', async () => {
    const fetchImpl = vi.fn<FetchLike>(async () => jsonResponse(releaseJson('v1.0.0')));
    await checkForUpdates(fetchImpl);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0];
    expect(url).toBe(RELEASES_API_URL);
    expect(init?.method).toBe('GET');
    expect(init?.headers).toBeUndefined();
    expect(init?.body).toBeUndefined();
    expect(init?.credentials).toBe('omit');
    expect(init?.referrerPolicy).toBe('no-referrer');
    expect(init?.signal).toBeInstanceOf(AbortSignal);
  });

  it('reports up-to-date when the latest tag equals the current version', async () => {
    const result = await checkForUpdates(async () => jsonResponse(releaseJson(`v${CURRENT_APP_VERSION}`)));
    expect(result).toEqual({
      status: 'up-to-date',
      currentVersion: CURRENT_APP_VERSION,
      latestVersion: CURRENT_APP_VERSION,
    });
  });

  it('reports up-to-date when the running build is newer than the latest release', async () => {
    const result = await checkForUpdates(async () => jsonResponse(releaseJson('v0.9.0')));
    expect(result.status).toBe('up-to-date');
  });

  it('reports an available update with tag, release URL and assets', async () => {
    const result = await checkForUpdates(async () => jsonResponse(releaseJson('v1.10.0')));
    expect(result.status).toBe('update-available');
    if (result.status === 'update-available') {
      expect(result.latestVersion).toBe('1.10.0');
      expect(result.tag).toBe('v1.10.0');
      expect(result.releaseUrl).toBe(`${RELEASE_BASE}/tag/v1.10.0`);
      expect(result.assets).toHaveLength(1);
      expect(result.assets[0].url.startsWith(`${RELEASE_BASE}/download/`)).toBe(true);
    }
  });

  it('returns a calm error when the release URL points somewhere else', async () => {
    const result = await checkForUpdates(async () =>
      jsonResponse(releaseJson('v9.0.0', { html_url: 'https://evil.example.com/download' })),
    );
    expect(result.status).toBe('error');
  });

  it('returns a calm error when offline', async () => {
    const result = await checkForUpdates(async () => {
      throw new TypeError('Failed to fetch');
    });
    expect(result).toMatchObject({ status: 'error' });
    if (result.status === 'error') expect(result.message).toMatch(/offline|reach/i);
  });

  it('returns a calm error on GitHub rate limits', async () => {
    for (const status of [403, 429]) {
      const result = await checkForUpdates(async () => jsonResponse({ message: 'API rate limit exceeded' }, status));
      expect(result.status).toBe('error');
      if (result.status === 'error') expect(result.message).toMatch(/rate limit/i);
    }
  });

  it('returns a calm error on other HTTP failures and on bad JSON', async () => {
    const notFound = await checkForUpdates(async () => jsonResponse({ message: 'Not Found' }, 404));
    expect(notFound.status).toBe('error');
    const badJson = await checkForUpdates(async () => new Response('<html>not json</html>', { status: 200 }));
    expect(badJson.status).toBe('error');
  });

  it('aborts and returns a calm error when the request hangs past the timeout', async () => {
    let seenSignal: AbortSignal | undefined;
    const hanging: FetchLike = (_url, init) =>
      new Promise((_resolve, reject) => {
        seenSignal = init?.signal ?? undefined;
        seenSignal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
      });
    const result = await checkForUpdates(hanging, { timeoutMs: 20 });
    expect(seenSignal?.aborted).toBe(true);
    expect(result.status).toBe('error');
    if (result.status === 'error') expect(result.message).toMatch(/timed out/i);
  });

  it('never throws, even when no fetch is available', async () => {
    vi.stubGlobal('fetch', undefined);
    await expect(checkForUpdates()).resolves.toMatchObject({ status: 'error' });
  });
});
