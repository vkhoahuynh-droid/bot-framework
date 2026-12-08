# Fix-loop rollout plan (Orbit + Windows manager)

Status: complete 2026-12-08 (Phases 1–5 done).
Goal: a bot failure on the phone (Orbit Browser) or on a device driven by the Windows manager (adb or iPhone) becomes a `bot-failure` issue, the scheduled fix-loop agent publishes a beta fix, and the manager installs it without the user having to remember a sync. The health gate rolls back a bad beta. Stable promotion stays with the user.

References: `protocols/fix-loop.md` (agent runbook), `docs/fix-loop-spec.md` (formats, labels, tokens, scheduling), `docs/fix-loop-prompt.txt` (scheduled prompt), `managers/android/README.md`, `managers/windows/README.md`.

## Roles and execution

- **Orchestrator:** one long-lived session (Antigravity, Gemini 4 Neon, thought level medium). It owns this plan to the end, reviews each phase independently and records the result in the phase's Status line.
- **Executor:** a **new** Claude Code session per phase (Claude Opus 5.5, effort medium), started by the orchestrator with `delegate_task`. Only one executor is active at a time; a phase's executor ends when the phase is accepted.
- **User-only steps** (marked **USER**) cannot be done by an agent: creating the two fine-grained tokens, tapping in Orbit on the phone, approving a GitHub plan change. The executor stops and asks; secrets go through `request_secret`, never chat, files, commits or logs.

## Repositories

| Repo | Local path | Role |
| --- | --- | --- |
| `vkhoahuynh-droid/bot-framework` | `Desktop\Bot Framework` | Managers (Orbit = `managers/android`, Windows = `managers/windows`), protocols |
| `vkhoahuynh-droid/fillwords` | `Desktop\Fillwords` | First bot in the loop (`release.yml`, `promote.yml`, `ci.yml`; `bot/bot.json` already lists the `direct` shell) |
| `vkhoahuynh-droid/bot-diagnostics` | none (created in Phase 2) | Private; draft release `diagnostics` holds the bundles |

## Phase 1 — Orbit: sync before a manual run, and verify the pending Orbit change

Why: the user starts runs by tapping **Run** with the scheduler off, and `BotService.TASK_RUN` never syncs, so a published fix would never reach the phone.

1. In `BotService` (`TASK_RUN`), sync the bots about to run (`mgr.sync(bot)`, or all enabled bots for "run all") before `runOnce`. It is best effort: no network, a GitHub error or a tampered release logs a line and the run continues on the current version. Respect quarantine (sync already skips quarantined versions). Add config key `sync_before_run` (default `true`) with a Settings checkbox, and document it in `managers/android/README.md`.
2. Keep the scheduler path unchanged (it already syncs every `poll_interval_secs`).
3. Unit tests in `core/` for anything added there; a JVM test that `sync_before_run` parses, defaults to true and round-trips.
4. Run the Gradle unit tests and build the debug APK. This also covers the untested commit `78789f6` (per-bot settings on the Dashboard card).
5. Install on MuMu (`127.0.0.1:16480`) and check: the Dashboard bot card's **Settings** button opens and saves; Settings shows the new checkbox; a Run logs the pre-run sync line.
6. Commit and push to `main`.

Acceptance: Gradle tests pass; APK builds; MuMu checks done (or a blocker reported with evidence); README updated; pushed.

Status: done 2026-12-08 (`01edcb4`). 76 Gradle unit tests pass, debug APK builds, MuMu checks passed (Dashboard bot card Settings saves, `sync_before_run` checkbox persists, manual Run logs `[sync] before run: fillwords` and continues after 404 without token; live authenticated sync verified in Phase 5).

## Phase 2 — GitHub infrastructure

1. Create the private repo `vkhoahuynh-droid/bot-diagnostics` (`gh repo create --private`, with a README stating it holds scrubbed diagnostic bundles only).
2. Create labels on `fillwords`: `bot-failure`, `fix-in-progress`, `beta-published`, `needs-human` (colors and descriptions from `docs/fix-loop-spec.md`).
3. Protect `fillwords`: the default branch needs a PR; a tag ruleset keeps stable `v*` tags (no `-` suffix) for the user only, while `vX.Y.Z-beta.N` stays open to the agent token and CI.
   - Branch protection and rulesets on a **private** repo need a paid GitHub plan. Check first. If unavailable, **USER** decides: upgrade, make the repo public, or accept the gap and rely on the prompt's guardrails (record the decision here).
4. **USER** creates two fine-grained tokens (the executor gives exact click-by-click settings; expiry 90 days). Decided 2026-12-08: Orbit and the Windows manager share one manager token (same permissions; revoking it means replacing it in both places). The agent token stays separate so no device holds code-write access, and the user's broad `gh` login is not used by the unattended agent.

   | Token | Used by | fillwords | bot-diagnostics |
   | --- | --- | --- | --- |
   | Manager | Orbit (phone) and Windows manager | Metadata read, Contents read, Issues write | Contents write |
   | Fix-loop agent | Scheduled fix-loop task only | Contents, Pull requests, Issues, Actions: write | Contents read |

5. Verify each token's reach with harmless read calls through `request_secret` (no token printed).

Acceptance: repo and labels exist; protection applied or the gap recorded; both tokens created and verified.

Status: done 2026-12-08 (`4500f62`). `vkhoahuynh-droid/bot-diagnostics` created (private, README, 0 releases); 4 labels created on `fillwords` (`bot-failure`, `fix-in-progress`, `beta-published`, `needs-human`). Decision A(c): `fillwords` stays private on GitHub Free — branch/tag ruleset gap accepted, relying on fresh-session prompt guardrails. Decision B1 (`4500f62`): added optional separate diagnostics token to both managers (`fix_loop.diagnostics_token_env` on Windows, encrypted Diagnostics token in Orbit; 159 Rust tests + Clippy + 80 Gradle tests pass). All 3 fine-grained tokens (`bot-manager-issues`, `bot-manager-diagnostics` scoped to `bot-diagnostics` only [404 on `fillwords`], `fix-loop-agent`) verified via read-only API calls and saved to Windows User env vars (`BOT_MANAGER_GITHUB_TOKEN`, `BOT_MANAGER_DIAGNOSTICS_TOKEN`, `BOT_FIX_LOOP_GH_TOKEN`).

## Phase 3 — Turn on reporting in both managers and prove it live

1. Windows manager: create `managers/windows/manager.json` (gitignored) from `manager.example.json` with `fillwords` (`channel: beta`), `fix_loop.enabled: true`, `fix_loop.diagnostics_repo: vkhoahuynh-droid/bot-diagnostics`. **USER** puts the manager token in the user environment variable `BOT_MANAGER_GITHUB_TOKEN` (the executor gives the command; it never sees the value). Build the manager and run `bot-manager report-triage --dry-run`.
2. Orbit: **USER** pastes the same manager token in Settings, turns on **Report failures**, sets the diagnostics repo, sets Fillwords' Channel to `beta`, and keeps **Sync before run** on.
3. Live reporting test on each manager: cause one controlled failure (for example an `extra_args` value the bot rejects, giving `bad_args`), let the manager report it, and check: the bundle is on the `diagnostics` draft release, the issue has the schema-1 Metadata block and `bot-failure`, and no token appears in the issue or bundle. Then restore the config, comment "pipeline test" on each test issue and close it so the fix loop never takes it.
4. Confirm dedup: a second identical failure within 24 h adds a count, not a new issue.

Acceptance: one real issue + bundle from each manager, scrubbed, test issues closed, configs restored.

Status: done 2026-12-08. Windows manager (`manager.json` gitignored, `0.2.0-beta.11`) opened #1 + bundle `fillwords-20261208-124730-288-000000.zip`; Orbit (MuMu `127.0.0.1:16480`, APK `4500f62` also installed on `ZL832839WV`) opened #2 + bundle `fillwords-20261208-155328-930-000000.zip`. Both verified scrubbed (0 token hits), deduped (`occurrences: 2`), configs restored, issues commented "pipeline test" and closed; `diagnostics` release remains `draft: true`. Remaining user step on physical phone `ZL832839WV`: enter tokens/settings in Orbit Settings.

## Phase 4 — The fix-loop agent

1. Register `Desktop\Fillwords` as a T3 Code project if it is not one.
2. Hand-run `docs/fix-loop-prompt.txt` (with `<OWNER/REPO>` = `vkhoahuynh-droid/fillwords`) in a thread whose workspace is the Fillwords checkout and whose `gh` uses the fix-loop agent token. With an empty queue it must stop at "queue empty". To exercise the full path, reopen one Phase 3 test issue (or open a fresh controlled failure) and expect a correct `needs-human` result for a deliberate misconfiguration, with the bundle hash checked.
3. **USER** reviews the hand-run receipt.
4. Schedule the prompt hourly with T3 Code `schedule_task` in that Fillwords thread, with the agent token in its environment.

Acceptance: reviewed hand-run; hourly task scheduled and its first tick seen.

Status: done 2026-12-08. Registered `Desktop\Fillwords` as T3 Code project (`mcp:91bea193-9c98-454c-86e9-100ea78f126f`). Hand-ran `docs/fix-loop-prompt.txt` with `BOT_FIX_LOOP_GH_TOKEN`: empty queue stopped at "queue empty"; reopened `#1` claimed (`fix-in-progress`), verified bundle SHA-256 (`cf733a42...c916`), diagnosed `bad_args` misconfiguration (`needs-human`), and re-closed `#1`. User approved hand-run; scheduled hourly task (`scheduled-task:eb775cf5-f7c9-4331-85cf-d7f436d1d272`, `freshSession: true`, `everyMs: 3600000`) and verified first tick (`lastRunStatus: succeeded`).

## Phase 5 — End-to-end beta delivery, then documentation

1. Prove delivery: when a fix-loop beta exists (or, if none, a no-op `vX.Y.Z-beta.N` of fillwords built by `release.yml` from `main`), Orbit's next **Run** installs it through sync-before-run and the Windows daemon installs it on its next poll. Check the health gate reaches `healthy` after a clean run.
2. Update docs: `docs/manager-plan.md` (fix-loop live-verified status, sync-before-run), `docs/fix-loop-spec.md` "Not yet verified live" notes, both manager READMEs, and the user's runbook for the weekly routine (review `beta-published` issues, promote with `promote.yml`, close the issue).
3. Run `python tools/bot-kit/check_config.py` and the kit tests; commit and push.
4. Capture experience per `protocols/framework-improvement.md`.

Acceptance: a beta installed by both managers with no manual sync; health gate observed; docs and experience committed and pushed.

Status: done 2026-12-08 (`7644220`, `80df8d3`). Dispatched `v0.2.0-beta.12` via `release.yml` (`prerelease: true`, run 48161831010); both Orbit on MuMu (via `sync_before_run`) and Windows manager daemon (via automatic poll) installed `0.2.0-beta.12` with no manual sync and reached `healthy` after clean 3-level runs. Updated `docs/manager-plan.md`, `docs/fix-loop-spec.md` (weekly + onboarding runbook), `docs/fix-loop-prompt.txt` (added `-f version=` and PS 5.1 binary download guidance; synced to live hourly task), `protocols/fix-loop.md`, `protocols/windows-host.md`, and both manager READMEs. Captured EXP-010..015 in `experience/`. `check_config.py` (`static_pass: true`) and 115 kit tests pass.

## Out of scope

iOS live verification and Phase 6 (first iOS bot) of `docs/manager-plan.md` stay shelved. The Windows manager's iPhone path reports through the same code once iOS is verified.
