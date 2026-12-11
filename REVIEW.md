# Review Guide

The code-review agent reads this file at review time. It holds judgement calls only; names, schemas and formats are enforced by tests and CI, so they are not repeated here.

For each change, find the first rule it touches and check it against the diff, not against the PR description.

## 1. A control that claims an action has a test that sees the action happen

- Rule: every Control Deck button, toggle or menu item that says it does something (launch, reset, apply, clear) comes with a test that observes the Runtime or the filesystem actually change. A control that cannot do the thing yet is visibly labelled "Preview".
- Why: v1.0.0 and v1.0.1 shipped a "Launch Runtime" button that only flipped UI state on a timer, and several reviews passed it because the UI looked right.

## 2. A setting either reaches the Runtime or says "Not wired yet"

- Rule: every user-facing Tuning Profile setting and every "applied launch parameter" shown in the Control Deck has a test showing the chosen value arrives in the Runtime. A setting without that test carries the label "Not wired yet".
- Why: the Deck displayed many settings and parameters the Runtime never read, so users believed they had tuned something they had not.

## 3. A number or claim has a named measurement, or it is removed

- Rule: every figure or claim in README.md, CHANGELOG.md, the site, release notes and outside replies (size, timing, "protection", GPU support) names the measurement in the change that produced it. Without one, delete the claim or mark it "not measured".
- Why: release notes and an outside reply briefly claimed an app size and "0 Hz idle protection" in a live game that nobody had measured.

## 4. Data that crosses a boundary changes together with its contract fixtures

- Rule: when a field, value or meaning changes between the Control Deck UI, the backend and the Runtime (a Telemetry Frame, a Tuning Profile, a Preflight Health result), the same change updates the contract fixtures on both sides.
- Why: each side passes its own tests against stale fixtures while the real hand-off between them is broken.

## 5. The repo holds nothing from a protected title

- Rule: keep every file, test, log, screenshot and sample free of references to copyrighted game files, encryption keys, DRM handling or decryption; ask the author to remove any that appear.
- Why: the Clean-Room Win standard and the legal boundary in CONTRIBUTING.md depend on the repo staying clean without exception.

## How to report

- Rule: report a finding only when you can point to the diff line and say what a user or the Runtime would do wrong.
- Why: findings that cannot be traced to behaviour cost the author time and hide the real ones.
