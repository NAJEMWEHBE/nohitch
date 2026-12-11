// Types for ./autoTuneCore.mjs, so the TypeScript Control Deck can import the shared core.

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
}

export interface HardwareProfileRecommendation {
  profileId: string;
  /** e.g. "DLSS SR Quality + DLSS Frame Gen", "FSR 3.1 Balanced", "XeSS Quality", "Native (no vendor upscaler)". */
  upscalerMode: string;
  /** "reflex-framegen-vrr" | "vrr-tearing-qpc" | "flip-discard-vsync" */
  presentMode: string;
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
