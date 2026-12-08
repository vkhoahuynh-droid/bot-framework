<!-- Managed by tools/bot-kit/experience.py from experience/index.json. Do not edit by hand; use the CLI, then `python tools/bot-kit/experience.py render`. -->
# Experience history

Read this before changing the framework (`protocols/framework-improvement.md`). Rules: one item per distinct friction; `bump` a matching open item instead of adding a duplicate; `merge` duplicates (same tag or target); after the fix lands, `resolve` the item and `prune` it into `ARCHIVE.md`.

## Active / Open Friction & Proposals

| ID | Count | Tag | Summary | Proposed target | Status | First seen | Last seen | Seen in |
| --- | ---: | --- | --- | --- | --- | --- | --- | --- |
| EXP-015 | 1 | fix-loop-noise | Each manager keeps its own known_unknown_reasons, so the first clean (ok) runs of a no-op beta on two managers opened two different issues (#3, #4) for already-seen unknown reasons with different fingerprints; the hourly agent will spend runs on them | `docs/fix-loop-spec.md` | open | 2026-12-08 | 2026-12-08 | fix-loop-rollout-live |

## Recent Sessions

| Date | Session | Bot | Stack | Mode | Status | Items | Entry |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 2026-12-08 | fix-loop-rollout-live | Fillwords | Rust bot; Windows manager (Rust) + Orbit Android manager (Kotlin) on MuMu; GitHub Actions; T3 Code scheduled task | Maintenance (fix-loop rollout Phases 1-5) | imported | EXP-010, EXP-011, EXP-012, EXP-013, EXP-014, EXP-015 | `experience/entries/2026-12-08-fix-loop-rollout-live.md` |
| 2026-12-07 | fillwords-phone-bringup-measured-vision | Fillwords | Rust (fillwords-core/fillwords-bot), Android via Orbit manager and windows-adb; rooted KernelSU phone + MuMu | Repair / Stabilization | imported | EXP-001, EXP-002, EXP-003, EXP-004, EXP-005, EXP-006, EXP-007, EXP-008, EXP-009 | `experience/entries/2026-12-07-fillwords-phone-bringup-measured-vision.md` |
