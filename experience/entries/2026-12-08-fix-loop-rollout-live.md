# Experience entry: fix-loop-rollout-live

- Date: 2026-12-08
- Bot/game: Fillwords
- Stack/platform: Rust bot; Windows manager (Rust) + Orbit Android manager (Kotlin) on MuMu; GitHub Actions; T3 Code scheduled task
- Mode: Maintenance (fix-loop rollout Phases 1-5)
- Kit version/commit: 7644220
- Summary: Fix loop taken live: tokens, labels, diagnostics repo, reporting from both managers, hourly agent task, and no-manual-sync beta delivery with the health gate reaching healthy.

## What worked well
- No-op beta (`release.yml -f version=0.2.0-beta.12`) as a delivery probe: Orbit sync_before_run and the Windows daemon's start-up poll both installed it, and one clean run turned health healthy.
- Controlled `bad_args` via an unknown `extra_args` flag as a safe live reporting test; close with a "pipeline test" comment.
- Verifying each fine-grained token with harmless read calls (expect 404 outside its scope) before use.

## Friction, gaps & failures
- [fix-loop-tokens] A fine-grained PAT has one permission set for all selected repos, so one manager token cannot be Contents: read on bot repos and Contents: write on the diagnostics repo (target: docs/fix-loop-spec.md)
- [github-plan] Branch protection and tag rulesets on a private repo return 403 on GitHub Free; the stable-tag guard could not be enforced (target: docs/fix-loop-spec.md)
- [fix-loop-prompt] The prompt's `gh workflow run release.yml --ref fix/...` omitted the required `version` input, so the agent's first real beta dispatch would fail (target: docs/fix-loop-prompt.txt)
- [windows-host] PowerShell 5.1 corrupted the binary bundle download (`>` redirection) and split curl headers built through Start-Process, producing a false hash mismatch; also dropped `"` in `--jq` args and emitted JSON arrays as one object (target: protocols/windows-host.md)
- [fix-loop-backlog] Turning on fix_loop on a phone with old run history would have opened issues for every old needs_triage run (target: docs/fix-loop-spec.md)
- [fix-loop-noise] Each manager keeps its own known_unknown_reasons, so the first clean (ok) runs of a no-op beta on two managers opened two different issues (#3, #4) for already-seen unknown reasons with different fingerprints; the hourly agent will spend runs on them (target: docs/fix-loop-spec.md)

## Workarounds used
- Dismissed the phone's backlog before enabling reporting.
- Accepted the ruleset gap (decision A(c)) and relied on fresh-session prompt guardrails.

## Proposed framework improvements
- [fix-loop-tokens] Optional separate diagnostics token in both managers (target: docs/fix-loop-spec.md) (status: proposed)
- [github-plan] Document the Free-plan 403 and the three choices (upgrade, public, accept gap) (target: docs/fix-loop-spec.md) (status: proposed)
- [fix-loop-prompt] Pass `-f version=X.Y.Z-beta.<N+1>` in the prompt and protocol (target: docs/fix-loop-prompt.txt) (status: proposed)
- [windows-host] Add the binary-download, native-quote, ConvertFrom-Json and Ctrl+C rows (target: protocols/windows-host.md) (status: proposed)
- [fix-loop-backlog] Runbook step: check the pending count (Dry run) before enabling fix_loop on a device with history (target: docs/fix-loop-spec.md) (status: proposed)
- [fix-loop-noise] Decide whether new unknown reasons from an `ok` run should open a bot-failure issue or only be counted/labelled lower priority, or share known reasons across managers (target: docs/fix-loop-spec.md) (status: proposed)
