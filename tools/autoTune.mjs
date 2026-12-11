// NoHitch all-hardware auto-tuner: Node wrapper. The logic lives in ./autoTuneCore.mjs
// (pure, shared with the Control Deck app); this file only reads ./hardwareProfiles.json.
// recommendHardwareProfile({ vendor, vramGb, ramGb, logicalCores, displayHz, dxrTier, gpuName?, bias?, vrr? })
import { readFileSync } from 'node:fs';
import { createAutoTuner } from './autoTuneCore.mjs';

const tuner = createAutoTuner(
  JSON.parse(readFileSync(new URL('./hardwareProfiles.json', import.meta.url), 'utf8')),
);

export const PROFILE_DATA = tuner.PROFILE_DATA;
export const recommendHardwareProfile = tuner.recommendHardwareProfile;
