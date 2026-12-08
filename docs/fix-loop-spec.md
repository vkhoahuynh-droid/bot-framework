# Fix loop specification (v1)

Reference for `protocols/fix-loop.md` (the agent runbook). It holds the architecture, the manager-side bundle, dedup and health-gate behaviour, the issue schema and the token table. The Windows manager side lives in `managers/windows` (`triage`, `bundle` and `store` modules); the Android manager implements the same formats. It builds on `protocols/bot-contract.md`.

## Architecture

```
Manager (run ends: needs_triage)                         User
  │ 1. zip collected/unknowns/<bot>/<run_id>/             ▲ 6. tests the beta, merges the PR,
  │    → draft release asset (diagnostics repo)           │    promotes to stable (promote.yml)
  │ 2. open or update a `bot-failure` issue (bot repo)    │
  ▼                                                       │
GitHub Issues (queue) ──▶ T3 Code scheduled task ──▶ fix PR + beta pre-release
                           3. claim, fetch bundle        5. label `beta-published`
                           4. diagnose, fix, validate
Manager (next sync): installs beta (beta devices) or stable ──▶ health gate ──▶ auto-rollback + quarantine
```

There is no inbound call into T3 Code. Open issues labelled `bot-failure` are the queue, and a T3 Code scheduled task polls them (`docs/fix-loop-prompt.txt`).

**Live status (2026-12-08, `docs/fix-loop-rollout-plan.md`).** Every step above has run against real GitHub with fine-grained tokens:
- Reporting, scrubbing (0 token hits) and dedup (`occurrences: 2`) from both managers: Windows `#1` and Orbit on MuMu `#2`.
- The hourly scheduled fix-loop task: an empty queue stops at "queue empty"; a claimed issue gets its bundle SHA-256 checked and ends `needs-human`.
- Beta delivery with no manual sync: `v0.2.0-beta.12`, built by `release.yml`, was installed by Orbit's `sync_before_run` on a **Run** and by the Windows daemon's first poll. The health gate reached `healthy` on both after one clean run.

The stable-tag ruleset is not live: `fillwords` is private on GitHub Free, where rulesets return 403. This gap was accepted (see Tokens).

## Manager side

Turn it on with `fix_loop.enabled: true` in `manager.json` (see `managers/windows/README.md`). Reports run after every `run-once`, after each run and each release poll in `daemon`, and on demand with `bot-manager report-triage [--dry-run]`.

What gets reported: every `history.jsonl` record with `needs_triage` that is not yet in `<data_dir>/collected/reported.json`. That covers error, bad_args, stuck, spawn_error and unsupported_game outcomes, stalls, a wall timeout with no level done, protocol violations, unknown reasons the bot never reported before, and automatic rollbacks.

Bundle: a deterministic stored `.zip` named `<bot>-<run_id>.zip`. It holds `record.json` (the manager's run record), `bundle.json` (file list with sizes and SHA-256, plus anything truncated or omitted), then `index.json`, `report.json`, `events.jsonl`, `stderr.log`, `last_*.png` and `unknown/*`, in that order. The total stays under `max_bundle_bytes` (default 10 MiB). A log that does not fit keeps its tail, and a screenshot that does not fit is left out and listed in `bundle.json`. Before archiving, the manager removes its GitHub token from every file and, in text files, anything shaped like a GitHub token. Bundles still hold device serials and local paths, so keep the diagnostics repo private.

Upload: the manager uses the draft release tagged `draft_release_tag` (default `diagnostics`) on `diagnostics_repo`, or on the bot repo when that is unset. It creates the release if it is missing, as a draft pre-release without `bot.json`, so no manager ever installs it. A retry replaces an asset of the same name. The token goes only to the GitHub API host and the upload host (`uploads.github.com`, or `/api/uploads` on GitHub Enterprise).

Optional separate diagnostics token (decision B1): a fine-grained PAT has one permission set for all of its repositories. So one token cannot have Contents: write on the diagnostics repo and only Contents: read on the bot repos. Set the second token as follows:
- Windows: `fix_loop.diagnostics_token_env`, the name of an environment variable such as `BOT_MANAGER_DIAGNOSTICS_TOKEN`.
- Orbit: Settings, then **Diagnostics GitHub token**.

The second token is used only for the bundle calls on `diagnostics_repo` (draft-release lookup and create, asset upload and replace). Sync, discovery, labels and issues keep the main token. Both tokens are scrubbed from bundles, issues and logs. Without a second token, the main token does everything.

### Dedup

- Fingerprint: the first 16 hex characters of SHA-256 over the bot, the version, the sorted triage reasons (without the `auto-rolled back` reason) and the fatal error code. The device, the run id and the error message are not part of it, so one failure on three phones is one issue.
- Within `dedup_window_secs` (default 86400) of the last report for a fingerprint, more runs are only counted in `reported.json`. An automatic rollback is still announced with a comment.
- After the window, the manager searches open issues labelled with the queue label for `<!-- bot-failure-fingerprint: <fp> -->`. If one matches, it posts one short occurrence comment, with no new bundle. If none matches (the issue was closed, or never existed), it uploads a bundle and opens a new issue.
- A failed report is not recorded and is retried on the next pass. At most 10 new issues are opened per pass; the rest wait. `reported.json` is written atomically, so dedup survives restarts.

### Health gate and automatic rollback

`health_check` is on by default. After `sync` installs a new version, the channel's `health` is `pending`.
- A clean run (`ok` with no protocol violations, or a wall timeout after at least one level) counts toward `min_success_runs` (default 1). Reaching it makes the version `healthy`, and the gate stops counting.
- A run whose outcome is in `rollback_on_outcomes` (default `error`, `bad_args`, `stuck`, `timeout`), or that broke the protocol, counts as a failure. A stall, or a wall timeout with no level done, counts as `timeout`. After `max_failures_before_rollback` failures in a row (default 2), the manager rolls back to `previous` (re-verified first) and quarantines the failed version. The run record gets `auto_rolled_back`, `rolled_back_from` and `rolled_back_to`, and is marked for triage.
- `device`, `cancelled`, `root_required`, `unsupported_game` and `spawn_error` are neutral: an unplugged phone never causes a rollback.
- `sync` does not install a quarantined version again. A newer release installs normally and drops older quarantine entries. `bot-manager unquarantine <bot> [<version>] [--channel ch]` clears an entry by hand. `status` shows health and quarantine.
- With no `previous` version (first install), the gate counts failures but cannot roll back, and logs that.

## Issue format (schema 1)

Title: `[bot-failure] <bot> <version>: <first triage reason> (<fingerprint>)`. The body starts with the marker comment and has a short summary, then a `### Diagnostic bundle` section with a `gh api` command that fetches the asset by id. Last comes a `### Metadata` section with one fenced `json` block:

| Key | Meaning |
| --- | --- |
| `schema` | `1` |
| `fingerprint` | Dedup key (16 hex characters) |
| `bot`, `version`, `channel`, `device`, `run_id` | What ran where |
| `outcome`, `exit_code`, `timeout`, `levels_done` | How it ended (`timeout`: `wall`, `stall` or null) |
| `triage_reasons`, `unknown_reasons`, `new_unknown_reasons`, `fatal_error` | Why it was flagged (bot-provided text, sanitized) |
| `auto_rolled_back`, `rolled_back_from`, `rolled_back_to` | Health-gate rollback, if any |
| `bundle_repo`, `bundle_tag`, `bundle_release_id`, `bundle_asset_id`, `bundle_asset_name`, `bundle_size`, `bundle_sha256` | Where the bundle is and its hash |
| `manager_version` | Reporting manager |

New keys may be added without changing `schema`, so readers ignore unknown keys. Bot-provided strings are sanitized before they reach the issue. They become one line with no backticks, `@` mentions or HTML, and no token. Inside the JSON, `` ` ``, `@` and `<` are written as `\u` escapes.

## Labels

| Label | Color | Set by | Meaning |
| --- | --- | --- | --- |
| `bot-failure` | `B60205` | Manager (first `issue_labels` entry) | In the queue. **Never remove it**: managers dedup against open issues with this label. |
| `fix-in-progress` | `FBCA04` | Fix-loop agent | Claimed. Other runs skip it. A claim older than 24 h without a new commit or comment may be taken over. |
| `beta-published` | `0E8A16` | Fix-loop agent | A beta with the fix is published, and `fix-in-progress` is removed. Waiting for the user. |
| `needs-human` | `5319E7` | Fix-loop agent | Not fixable by the agent, for example a game update that needs APK analysis or a device or account problem. The reason goes in a comment. |

Create them once per bot repo, for example `gh label create bot-failure --color B60205 --description "In the fix-loop queue (set by manager). Never remove: managers dedup on it." -R <owner/repo>`. A manager also creates missing `issue_labels` itself, but without these colors and descriptions.

The user closes the issue after promoting the fix to stable. If the same failure comes back, the manager opens a new issue.

## Tokens (fine-grained, least privilege)

| Holder | Repositories | Permissions |
| --- | --- | --- |
| Manager (on each PC or phone) | Bot repos | Metadata: read, Contents: read, Issues: write |
| Manager diagnostics token (optional, B1) | Diagnostics repo (`fix_loop.diagnostics_repo`) only | Contents: write (draft release and assets). Without it, the main manager token must cover this repo too |
| Fix-loop agent (T3 Code host) | Bot repos | Contents: write (fix branch), Pull requests: write, Issues: write, Actions: write (dispatch the beta release run) |
| Fix-loop agent | Diagnostics repo | Contents: read |

Set `diagnostics_repo`. Without it, the manager needs Contents: write on the bot repo itself, which would let a stolen device token push code or publish releases. Protect the bot repo's default branch (PR plus the user's review) and stable tags. A ruleset should keep `v*` tags without a `-` pre-release suffix for the user alone, so the agent cannot publish stable. On GitHub Free, branch protection and rulesets on a **private** repo return 403. In that case, choose one of three options: upgrade the plan, make the repo public, or accept the gap and rely on the prompt's guardrails (as decided for `fillwords`, decision A(c)). Managers read the token from the environment variable named by `github_token_env`. It is never written to disk, logs, bundles or issues. The scheduled agent gets its token as `GH_TOKEN` in the task's environment only (for example `BOT_FIX_LOOP_GH_TOKEN`). It never uses the user's broad `gh auth login`.

## Scheduling (T3 Code)

The prompt is `docs/fix-loop-prompt.txt` in the Bot Framework repo; the kit installer does not copy it. Schedule it with T3 Code `schedule_task` in a thread whose workspace is a bot repo checkout, with the agent token in its environment. Hourly is enough, since managers report at most once per fingerprint per day. Run the prompt once by hand and review the result before you schedule it. Each bot repo gets its own scheduled task, or one task loops over a list of repos it was given. The prompt checks the queue before loading any protocol, so an empty queue costs one `gh issue list` call.

## User runbook

### Weekly routine
1. **Review.** Open the bot repo's issues labelled `beta-published` (`gh issue list --label beta-published -R <owner/repo>`). Each one links a fix PR and a beta version. Beta devices have already installed that beta and gated it. Check the manager's `status` or the Orbit Dashboard: the version should be `healthy` and not quarantined. Also look at the run history.
2. **Review the PR.** Read the root cause, the diff and the validation results, and check that CI is green. Merge it yourself if it is good. The agent never merges.
3. **Promote.** Run `promote.yml` on that beta tag: `gh workflow run promote.yml -f tag=vX.Y.Z-beta.N -R <owner/repo>`, or use the Actions tab. Stable devices pick it up on their next poll or **Run**.
4. **Close the issue** with a short note naming the stable version. If the failure comes back, the manager opens a new issue.
5. **Triage the rest.** For `needs-human` issues, read the agent's comment, then fix the device, account or game update by hand, or close the issue. Leave `bot-failure` on every issue you keep open.

### Onboarding a new bot
1. **Labels.** Create the four labels above, with their colors and descriptions, on the new bot repo.
2. **Agent token.** Add the repo to the `fix-loop-agent` token's repository list (Contents, Pull requests, Issues, Actions: write). If the bot uses a separate diagnostics token, also add the repo to the manager token (Contents: read, Issues: write). The diagnostics token keeps only the diagnostics repo.
3. **Managers.**
   - Orbit: **Discover & Sync** finds any repo with a schema-1 `bot.json` release, then set the bot's Channel.
   - Windows: add a `bots[]` entry to `manager.json` (`repo`, `channel`, `persistent_data_dir`) and run `bot-manager report-triage --dry-run` to check the setup.
   - Keep `fix_loop.enabled` and `diagnostics_repo` as they are.
4. **Fix-loop agent.**
   - Register the bot checkout as a T3 Code project.
   - Hand-run `docs/fix-loop-prompt.txt` once with `<OWNER/REPO>` filled in. An empty queue must stop at "queue empty".
   - Schedule the prompt hourly in that project's thread with `schedule_task` (`freshSession: true`, `GH_TOKEN` set from `BOT_FIX_LOOP_GH_TOKEN`).

Before you turn on `fix_loop` on a device that already has run history, check the pending count first: Orbit's **Dry run**, or `report-triage --dry-run` on Windows. Every unreported `needs_triage` record, however old, becomes an issue on the first pass (up to 10 per pass). Clear an old backlog first, as was done on the phone in the rollout, so the queue holds only current failures.
