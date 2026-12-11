/// <reference types="vite/client" />
import { describe, expect, it } from 'vitest';
import nvidiaFilesRs from '../src-tauri/src/nvidia_files.rs?raw';
import launcherRs from '../src-tauri/src/launcher.rs?raw';
import { LAUNCHER_EXTRAS, planRuntimeEnv } from '../src/contracts/launch';
import { describeProfile, STOCK_PROFILES } from '../src/contracts/telemetry';
import { launchValue, changedSettings, type SettingsState } from '../src/contracts/settingOrigins';
import { restoreDeckChoices } from '../src/contracts/deckChoices';
import {
  NVIDIA_FILES,
  STREAMLINE_ZIP_BYTES,
  STREAMLINE_ZIP_SHA256,
  STREAMLINE_ZIP_URL,
  STREAMLINE_VERSION,
  describeNvidiaFiles,
  nvidiaFilesButton,
  downloadSizeText,
} from '../src/contracts/nvidiaFiles';

const base: SettingsState = { profile: { ...STOCK_PROFILES[1] }, overrides: {} };
const withPresent = (presentMode: SettingsState['profile']['presentMode']): SettingsState => ({
  ...base,
  profile: { ...base.profile, presentMode },
});

describe('FSR frame generation as a present mode', () => {
  it('sends LARP_FRAME_GENERATOR=fsr with an upscaler on', () => {
    const plan = planRuntimeEnv({ telemetry: true, upscalerMode: 'fsr', presentMode: 'frame_gen_fsr' });
    expect(plan.set).toContainEqual(['LARP_FRAME_GENERATION', '2x']);
    expect(plan.set).toContainEqual(['LARP_FRAME_GENERATOR', 'fsr']);
    expect(plan.warnings).toEqual([]);
  });

  it('the profile text names the generator that is sent', () => {
    const fsr = describeProfile({ ...STOCK_PROFILES[1], presentMode: 'frame_gen_fsr' });
    expect(fsr).toContain('FSR Frame Generation');
    expect(fsr).not.toContain('DLSS Frame Generation');
    const off = describeProfile({ ...STOCK_PROFILES[0], presentMode: 'frame_gen_fsr' }); // native: nothing generated
    expect(off).not.toMatch(/Frame Generation/);
  });

  it('the launch value tells the two generators apart, so switching one for the other is a change', () => {
    expect(launchValue('frame-generation', withPresent('frame_gen_dlss_g'))).toBe('dlss');
    expect(launchValue('frame-generation', withPresent('frame_gen_fsr'))).toBe('fsr');
    expect(launchValue('frame-generation', withPresent('vsync'))).toBe('off');
    expect(changedSettings(withPresent('frame_gen_dlss_g'), withPresent('frame_gen_fsr'))).toEqual(['frame-generation']);
  });

  it('a saved FSR frame generation choice is restored', () => {
    const restored = restoreDeckChoices({
      version: 1,
      hardwareTier: 'amd-rdna',
      profile: { ...STOCK_PROFILES[1], presentMode: 'frame_gen_fsr' },
      overrides: {},
    });
    expect(restored?.profile.presentMode).toBe('frame_gen_fsr');
  });
});

describe('what the launcher adds to make frame generation run', () => {
  const names = LAUNCHER_EXTRAS.map((line) => line.split('=')[0]);

  it('names the AMD runtime folder, the NVIDIA files folder and the DLSS model folder', () => {
    expect(names).toEqual(expect.arrayContaining(['LARP_FSR_PATH', 'LARP_STREAMLINE_DIR', 'LARP_DLSS_PATH']));
  });

  it('the AMD folder in the preview is the one the launcher looks in', () => {
    const folder = /pub const FIDELITYFX_DIR_NAME: &str = "([^"]+)";/.exec(launcherRs)?.[1];
    expect(folder).toBeTruthy();
    expect(LAUNCHER_EXTRAS.find((l) => l.startsWith('LARP_FSR_PATH='))).toContain(`${folder}\\`);
  });
});

describe('NVIDIA frame generation files: the Deck and the backend pin the same release', () => {
  const rust = (name: string) => new RegExp(`pub const ${name}: [^=]+=\\s*([^;]+);`).exec(nvidiaFilesRs)?.[1]?.trim();

  it('same URL, SHA-256, size and version as src-tauri/src/nvidia_files.rs', () => {
    expect(rust('STREAMLINE_ZIP_URL')).toBe(JSON.stringify(STREAMLINE_ZIP_URL));
    expect(rust('STREAMLINE_ZIP_SHA256')).toBe(JSON.stringify(STREAMLINE_ZIP_SHA256));
    expect(rust('STREAMLINE_ZIP_BYTES')?.replace(/_/g, '')).toBe(String(STREAMLINE_ZIP_BYTES));
    expect(rust('STREAMLINE_VERSION')).toBe(JSON.stringify(STREAMLINE_VERSION));
  });

  it("is NVIDIA's own release on GitHub, pinned by version and SHA-256", () => {
    expect(STREAMLINE_ZIP_URL).toBe(
      `https://github.com/NVIDIA-RTX/Streamline/releases/download/v${STREAMLINE_VERSION}/streamline-sdk-v${STREAMLINE_VERSION}.zip`
    );
    expect(STREAMLINE_ZIP_SHA256).toMatch(/^[0-9a-f]{64}$/);
  });

  it('places every file the Runtime looks for (streamline.rs), and the DLSS model', () => {
    for (const f of ['sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlssg.dll', 'nvngx_dlss.dll']) {
      expect(NVIDIA_FILES).toContain(f);
      expect(nvidiaFilesRs).toContain(`"${f}"`);
    }
  });

  it('shows the size before anything is downloaded', () => {
    expect(downloadSizeText(STREAMLINE_ZIP_BYTES)).toBe('276 MB');
    const text = describeNvidiaFiles({ ready: false, folder: 'X', missing: ['sl.interposer.dll'] });
    expect(text).toContain('276 MB');
    expect(text).toMatch(/NVIDIA/);
    expect(describeNvidiaFiles({ ready: true, folder: 'X', missing: [] })).toMatch(/ready/i);
  });

  it('tells RTX 20 and 30 owners they gain the DLSS upscaler only, not frame generation', () => {
    const missing = { ready: false, folder: 'X', missing: ['nvngx_dlss.dll'] };
    const older = describeNvidiaFiles(missing, false);
    expect(older).toContain('276 MB');
    expect(older).toMatch(/DLSS upscaler only/);
    expect(older).toMatch(/Frame Generation needs an RTX 40 or 50/);
    expect(older).not.toMatch(/Until then, FSR Frame Generation is used/);
    const readyOlder = describeNvidiaFiles({ ready: true, folder: 'X', missing: [] }, false);
    expect(readyOlder).toMatch(/DLSS upscaler/);
    expect(readyOlder).not.toMatch(/Frame Generation can run/);
    // RTX 40 and 50: the files bring DLSS frame generation and the DLSS upscaler.
    expect(describeNvidiaFiles(missing, true)).toMatch(/DLSS Frame Generation/);
    expect(nvidiaFilesButton(false)).not.toMatch(/frame generation/i);
    expect(nvidiaFilesButton(true)).toMatch(/frame generation/i);
  });
});
