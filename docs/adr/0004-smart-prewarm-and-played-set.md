# 0004. Smart Pre-warm With Played Set and Wait-on-Miss Correctness

NoHitch defaults to **Smart Pre-warm**: both the menu hold and the world-load hold wait only for pipelines in the **Played Set** (both graphics and compute, seeded on a first cold run by a clean-room list of ~1,970 common early pipeline keys and expanded automatically from real draws and dispatches) plus exact quad-mask variants actually recorded in `quad-pipelines.txt` (avoiding target-set fan-out into thousands of uncached variants). Already-warm graphics and mesh pipelines skip allocation and queueing completely via the in-memory warm index before entering the queue. Unplayed pipelines — with unplayed compute pipelines sorted ahead of unplayed graphics — compile in a gentle background tail (up to 2 lowest-priority workers during active rendered frames that auto-pause on frame spikes, in-progress stalls, live pipeline waits, or tight **Commit Budget**, and ramp to full normal-priority speed during the startup menu hold, world-load phase build, pre-first-frame startup, and occluded/minimized windows). Because a clean-room title-agnostic runtime cannot inspect in-game UI state, animated pause menus that present frames at full rate stay in the gentle 2-worker tier. Any rare uncached pipeline encountered during gameplay waits briefly with watchdog feeding rather than dropping the draw, and users can still pick **Full Pre-warm** or **On-Demand** from the **Control Deck**.

## Considered Options

- **Full Pre-warm only:** Forces every user to wait at the menu and world load for all 60,000–84,000+ pipelines even though a typical play session draws only ~1,000–3,000 of them; even with engine speedups, cold GPU driver compilation remains bound by total pipeline count.
- **Skip missing draws on first use (zero-hitch pop-in):** Previously observed to drop one-time setup work carried across frames (hair strands, sky, and lighting caches), leaving visual corruption for minutes afterward.
- **Pure On-Demand with no menu hold:** Eliminates startup wait entirely but causes frequent first-time hitches across the opening minutes of play; kept only as an opt-in mode.

## Consequences

- First-run cold startup blocks on ~1,970 early seed pipelines (and subsequent starts block only on actually played graphics/compute pipelines plus exact drawn quad-mask variants) instead of ~60,623–84,000+ permutations, while warm graphics skip before queue allocation and `Queue` drains unplayed compute ahead of unplayed graphics in the background tail.
- Background tail workers must watch live frametime and **Commit Budget** pressure so **Frame Pacing** (1% and 0.1% lows) stays protected during active play.
- The **Control Deck** exposes **Smart Pre-warm** (Auto-Detect default), **Full Pre-warm**, and **On-Demand** wired directly to the **Runtime**.
