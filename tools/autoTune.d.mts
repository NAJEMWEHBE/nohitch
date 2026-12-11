// Types for ./autoTune.mjs (the Node wrapper around ./autoTuneCore.mjs).
import type { HardwareProfileData, HardwareProfileInput, HardwareProfileRecommendation } from './autoTuneCore.mjs';

export const PROFILE_DATA: Readonly<HardwareProfileData>;
export function recommendHardwareProfile(input: HardwareProfileInput): HardwareProfileRecommendation;
