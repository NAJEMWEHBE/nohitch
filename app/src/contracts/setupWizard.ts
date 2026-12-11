/**
 * Guided setup steps, split honestly: `performed` steps are real checks the desktop backend
 * runs today; every other step is a preview of planned work the Deck does not do yet.
 */
export interface SetupStep {
  id: string;
  title: string;
  detail: string;
  /** True only when a backend command really performs this step. */
  performed: boolean;
}

export const SETUP_PREVIEW_LABEL = 'Preview — these steps are not performed yet';

/** Label for recovery features and modes that have no code behind them. */
export const NOT_BUILT_LABEL = 'Not built yet';

export const SETUP_STEPS: SetupStep[] = [
  {
    id: 'probe',
    title: 'Host probe (read-only)',
    detail:
      'The desktop backend command probe_host_environment reads the OS, CPU threads and graphics adapter, and checks that the state folder is writable and that the shader cache and save folders do not overlap.',
    performed: true,
  },
  {
    id: 'bootstrap',
    title: 'Runtime component download and checksum check',
    detail: 'Planned: download runtime components and check each file before use. The Deck downloads nothing today.',
    performed: false,
  },
  {
    id: 'shaders',
    title: 'Shader Precision Guard validation',
    detail:
      'Planned: audit the replacement shader inventory on this PC. Today the Deck only counts the inventory bundled with the app.',
    performed: false,
  },
];

export type HostProbeRunState = 'not-run' | 'requested';

/** Status text for one step: only a performed step can ever read as checked. */
export function setupStepStatus(step: SetupStep, run: HostProbeRunState, hostProbeSummary: string | null): string {
  if (!step.performed) return 'Preview';
  if (hostProbeSummary) return 'Checked';
  if (run === 'requested') return 'No result (the probe runs only in the desktop app)';
  return 'Not run yet';
}
