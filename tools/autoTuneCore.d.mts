// Types for ./autoTuneCore.mjs, so the TypeScript Control Deck can import the shared core.

export type TunerBias = 'performance' | 'balanced' | 'quality';
export type TunerVrrAnswer = 'yes' | 'no' | 'unsure';
export type TunerCertainty = 'certain' | 'estimate';
export type TunerQualityTier = 'Native AA' | 'Quality' | 'Balanced' | 'Performance';
/** Why Frame Generation is off; null when it is on. */
export type TunerFrameGenBlock = 'fallback' | 'vendor' | 'no-dlss' | 'arch' | 'bias' | 'refresh' | null;

export type TunerReflexMode = 'off' | 'on' | 'boost';
export type TunerAnisotropyFloor = 8 | 16;
export type TunerTextureDetail = 'full' | '1';
export type TunerCoresMode = 'fast';

export interface TunerCertaintyBySetting {
  upscaler: TunerCertainty;
  upscalerQuality: TunerCertainty;
  frameGeneration: TunerCertainty;
  targetFps: TunerCertainty;
  compileWorkers: TunerCertainty;
  commitReserve: TunerCertainty;
  prewarmMode: TunerCertainty;
  subrenderWorkers: TunerCertainty;
  dred: TunerCertainty;
  reflex: TunerCertainty;
  anisotropy: TunerCertainty;
  textureDetail: TunerCertainty;
  cores: TunerCertainty;
}

export interface HardwareProfileInput {
  /** PCI vendor id (number or "0x10DE" / "VEN_10DE" / decimal string) or a vendor name. */
  vendor?: number | string;
  vramGb?: number;
  ramGb?: number;
  logicalCores?: number;
  displayHz?: number;
  /** 1.0 / 1.1, or the D3D12 enum value 10 / 11. */
  dxrTier?: number;
  /** DXGI adapter description, e.g. "NVIDIA GeForce RTX 4070". */
  gpuName?: string;
  /** What the user prefers; anything else counts as "balanced". */
  bias?: TunerBias;
  /** Whether the display has variable refresh rate; anything else counts as "unsure". */
  vrr?: TunerVrrAnswer;
}

export interface HardwareProfileRecommendation {
  profileId: string;
  /** e.g. "DLSS SR Quality + DLSS Frame Gen", "FSR 3.1 Balanced", "XeSS Native AA", "Native (no vendor upscaler)". */
  upscalerMode: string;
  /** "reflex-framegen-vrr" | "vrr-tearing-qpc" | "flip-discard-vsync" */
  presentMode: string;
  /** The title's own frame rate; with Frame Generation on, the screen shows about twice this. */
  targetFps: number;
  commitReserveGb: number;
  compileWorkersCap: number;
  subrenderWorkers: number;
  vramShieldEnabled: boolean;
  sparseUmaEnabled: boolean;
  reason: string;
  /** "nvidia" | "amd" | "intel" | "unknown" */
  vendor: string;
  arch: string;
  archLabel: string;
  frameGenEnabled: boolean;
  descriptorHeapMode: string;
  vramShieldMiB: number;
  lowCommitSafeCompile: boolean;
  /** The inputs as used, after unknown values were replaced by the defaults. */
  bias: TunerBias;
  vrr: TunerVrrAnswer;
  /** Display refresh as used, rounded to whole Hz. */
  displayHz: number;
  /** Highest on-screen frame rate to ask for. */
  outputFpsCap: number;
  frameGenBlock: TunerFrameGenBlock;
  upscalerQuality: TunerQualityTier;
  /** The tier VRAM alone would pick, before the bias. */
  baseUpscalerQuality: TunerQualityTier;
  /** Compile workers from the core count alone, before the low-RAM cap. */
  compileWorkersByCores: number;
  /** The core range of the sub-render table row used, e.g. "13 to 16". */
  subrenderCoresText: string;
  prewarmMode: 'smart';
  dred: 'off';
  reflex: TunerReflexMode;
  anisotropy: TunerAnisotropyFloor;
  textureDetail: TunerTextureDetail;
  cores: TunerCoresMode;
  certainty: TunerCertaintyBySetting;
}

export interface VendorProfileData {
  pciVendorId: string;
  label: string;
  aliases: string[];
  [key: string]: unknown;
}

export interface HardwareProfileData {
  vendors: Record<string, VendorProfileData>;
  thresholds: Record<string, unknown>;
  defaults: Record<string, number>;
  [key: string]: unknown;
}

export interface AutoTuner {
  readonly PROFILE_DATA: Readonly<HardwareProfileData>;
  recommendHardwareProfile(input: HardwareProfileInput): HardwareProfileRecommendation;
}

export function createAutoTuner(profileData: unknown): AutoTuner;
