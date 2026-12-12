# 0001. Fork Cleanly From the Pure Original Upstream Base (`cnf src_3 / 67a25de`)

We initialized NoHitch's repository directly from the pure original open-source runtime commit (`cnf src_3 / 67a25de`, GPL-3.0-or-later) as a fresh root commit with zero Vodka commit history, branding, or launcher code, because inheriting Vodka's commit history (quoted as 133 commits; not measured: no count command or compared revisions are recorded) would lock us into its ad-hoc launcher architecture, unbenchmarked patches, and maintenance debt.

## Considered Options

- **Fork from Vodka `v0.5.1` (`f57e5a4`) and strip its launcher:** Fastest short-term FPS parity, but permanently couples NoHitch's git lineage and internal engine hacks to Vodka's patch stack and makes root-cause graphics/shader regressions harder to isolate.
- **Pure original upstream base (`67a25de`) with zero outside reference:** Cleanest history, but wastes weeks re-discovering already-proven Windows/NVIDIA bug causes that were already analyzed and reviewed.
- **Pure original upstream base (`67a25de`) + Clean-Room Win adoption (Chosen):** Keeps an independent, crystal-clear root history just like Vodka and LarpCity originally started from, while letting us adopt previously reviewed fixes and verified architectural lessons strictly through NoHitch's test-first and benchmark gates.

## Consequences

- Every improvement above the pure original base must earn its way into NoHitch via a reproducing test, real measurement, and independent code review (see ADR 0002).
- NoHitch stays GPL-3.0-or-later and retains full upstream attribution to VIctory, XCL, and Darner in `README.md` (Credits); `LICENSE` holds the GPL-3.0 text.
