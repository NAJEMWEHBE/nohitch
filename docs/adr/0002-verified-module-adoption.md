# 0002. Strict Verification Gate for Clean-Room Engine & Shader Improvements

Every performance optimization, shader fix, graphics correction, or stability patch added to NoHitch — including ports of previously reviewed fixes — must land as a small, focused module with a reproducing failing-first test, a real before/after measurement (in addition to any invariant proof), and an independent code review before merging into `main`.

## Considered Options

- **Bulk-porting all upstream fork commits in one merge (quoted as 133; not measured):** Re-introduces untested regressions (such as audio crackling, placed-mip residency faults, and frame-pacing stutters seen in downstream fork releases) and defeats the purpose of a clean root.
- **Ad-hoc manual patching without benchmarks:** Risks adding CPU complexity or shader hacks that look faster on paper while hurting 1% lows or breaking specific scenes.
- **Strict Clean-Room Win gate (Chosen):** Requires that every change to `crates/*` and `shaders/replace/*` is understood, isolated, test-covered, reviewed, and backed by a real before/after measurement in addition to any invariant proof.

## Consequences

- Engine milestones advance in clean, auditable epics (Telemetry & Diagnostics -> Shader & Graphics Correctness -> Memory, Commit & Frame Pacing -> CPU/GPU Throughput & Upscaling).
- Any optimization that cannot prove a real gain or causes a visual/correctness regression is rejected or reverted cleanly.
