/**
 * NVIDIA's frame generation files (Streamline and the DLSS models).
 *
 * NVIDIA's licence for the DLSS files does not let them ship inside the GPL zip
 * (docs/adr/0006-frame-generation-runtimes.md), so the Deck fetches them from NVIDIA's
 * own release, only when the user clicks, after showing the size. The backend
 * (`src-tauri/src/nvidia_files.rs`) does the download, checks the pinned SHA-256 and
 * places the files where the Runtime looks (`LARP_STREAMLINE_DIR`); these values
 * mirror its constants (`tests/frameGeneration.test.ts` checks they match).
 */

export const STREAMLINE_VERSION = '2.14.16';
export const STREAMLINE_ZIP_URL =
  'https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip';
export const STREAMLINE_ZIP_SHA256 = '32041e51db0cab709a271b72a352281b690c2abbd669a827809401a5dd23956b';
export const STREAMLINE_ZIP_BYTES = 276_016_170;
/** NVIDIA's licence for the DLSS files, as the release carries it. */
export const NVIDIA_LICENCE_URL =
  'https://github.com/NVIDIA-RTX/Streamline/blob/v2.14.16/external/ngx-sdk/license.txt';

/** The files placed in the folder: Streamline, its plugins, and the DLSS frame generation and upscaling models. */
export const NVIDIA_FILES = [
  'sl.interposer.dll',
  'sl.common.dll',
  'sl.dlss_g.dll',
  'sl.reflex.dll',
  'sl.pcl.dll',
  'nvngx_dlssg.dll',
  'nvngx_dlss.dll',
] as const;

/** What `nvidia_frame_gen_status` and `get_nvidia_frame_gen_files` return (Rust `NvidiaFilesStatus`). */
export interface NvidiaFilesStatus {
  /** Every file the Runtime needs is in `folder`. */
  ready: boolean;
  folder: string;
  /** The files not there yet. */
  missing: string[];
}

/** A download size as the user reads it (decimal megabytes, as Windows Explorer's "MB" is not). */
export function downloadSizeText(bytes: number): string {
  return `${Math.round(bytes / 1_000_000)} MB`;
}

/**
 * One line for the Deck: ready, or what the download is and how big.
 * @param frameGenCard the card can run DLSS Frame Generation (RTX 40 or 50); an older RTX
 *   card gains only the DLSS upscaler from the files, and the text says so.
 */
export function describeNvidiaFiles(status: NvidiaFilesStatus | null, frameGenCard = true): string {
  const source = `NVIDIA's own release (Streamline ${STREAMLINE_VERSION}, ${downloadSizeText(STREAMLINE_ZIP_BYTES)}, under NVIDIA's licence)`;
  if (frameGenCard) {
    if (status?.ready) {
      return `NVIDIA's files are ready (Streamline ${STREAMLINE_VERSION}): DLSS Frame Generation and the DLSS upscaler can run on this card.`;
    }
    return (
      `DLSS Frame Generation and the DLSS upscaler need NVIDIA's files, which NoHitch may not ship: the Deck can ` +
      `download them from ${source}. Until then, FSR upscales and FSR Frame Generation is used.`
    );
  }
  if (status?.ready) {
    return `NVIDIA's files are ready (Streamline ${STREAMLINE_VERSION}): the DLSS upscaler can run on this card. DLSS Frame Generation needs an RTX 40 or 50 card, so any frame generation here is FSR's.`;
  }
  return (
    `On this card NVIDIA's files bring the DLSS upscaler only: DLSS Frame Generation needs an RTX 40 or 50 card, so ` +
    `any frame generation here stays FSR's. The Deck can download the files from ${source}. Until then, FSR upscales.`
  );
}

/** The download key's label: it names what the files bring this card. */
export function nvidiaFilesButton(frameGenCard: boolean): string {
  return frameGenCard ? 'Get NVIDIA frame generation files' : 'Get NVIDIA DLSS upscaler files';
}
