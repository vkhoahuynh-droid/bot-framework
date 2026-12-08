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

## Manager side

Turn it on with `fix_loop.enabled: true` in `manager.json` (see `managers/windows/README.md`). Reports run after every `run-once`, after each run and each release poll in `daemon`, and on demand with `bot-manager report-triage [--dry-run]`.

What gets reported: every `history.jsonl` record with `needs_triage` that is not yet in `<data_dir>/collected/reported.json`. That covers error, bad_args, stuck, spawn_error and unsupported_game outcomes, stalls, a wall timeout with no level done, protocol violations, unknown reasons the bot never reported before, and automatic rollbacks.

Bundle: a deterministic stored `.zip` named `<bot>-<run_id>.zip`. It holds `record.json` (the manager's run record), `bundle.json` (file list with sizes and SHA-256, plus anything truncated or omitted), then `index.json`, `report.json`, `events.jsonl`, `stderr.log`, `last_*.png` and `unknown/*`, in that order. The total stays under `max_bundle_bytes` (default 10 MiB). A log that does not fit keeps its tail, and a screenshot that does not fit is left out and listed in `bundle.json`. Before archiving, the manager removes its GitHub token from every file and, in text files, anything shaped like a GitHub token. Bundles still hold device serials and local paths, so keep the diagnostics repo private.

Upload: the manager uses the draft release tagged `draft_release_tag` (default `diagnostics`) on `diagnostics_repo`, or on the bot repo when that is unset. It creates the release if it is missing, as a draft pre-release without `bot.json`, so no manager ever installs it. A retry replaces an asset of the same name. The token goes only to the GitHub API host and the upload host (`uploads.github.com`, or `/api/uploads` on GitHub Enterprise).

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

| Label | Set by | Meaning |
| --- | --- | --- |
| `bot-failure` | Manager (first `issue_labels` entry) | In the queue. **Never remove it**: managers dedup against open issues with this label. |
| `fix-in-progress` | Fix-loop agent | Claimed. Other runs skip it. A claim older than 24 h without a new commit or comment may be taken over. |
| `beta-published` | Fix-loop agent | A beta with the fix is published, and `fix-in-progress` is removed. Waiting for the user. |
| `needs-human` | Fix-loop agent | Not fixable by the agent, for example a game update that needs APK analysis or a device or account problem. The reason goes in a comment. |

The user closes the issue after promoting the fix to stable. If the same failure comes back, the manager opens a new issue.

## Tokens (fine-grained, least privilege)

| Holder | Repositories | Permissions |
| --- | --- | --- |
| Manager (on each PC or phone) | Bot repos | Metadata: read, Contents: read, Issues: write |
| Manager | Diagnostics repo (`fix_loop.diagnostics_repo`) | Contents: write (draft release and assets) |
| Fix-loop agent (T3 Code host) | Bot repos | Contents: write (fix branch), Pull requests: write, Issues: write, Actions: write (dispatch the beta release run) |
| Fix-loop agent | Diagnostics repo | Contents: read |

Set `diagnostics_repo`. Without it, the manager needs Contents: write on the bot repo itself, which would let a stolen device token push code or publish releases. Protect the bot repo's default branch (PR plus the user's review) and stable tags. A ruleset should keep `v*` tags without a `-` pre-release suffix for the user alone, so the agent cannot publish stable. Managers read the token from the environment variable named by `github_token_env`. It is never written to disk, logs, bundles or issues.

## Scheduling (T3 Code)

The prompt is `docs/fix-loop-prompt.txt` in the Bot Framework repo; the kit installer does not copy it. Schedule it with T3 Code `schedule_task` in a thread whose workspace is a bot repo checkout, with the agent token in its environment. Hourly is enough, since managers report at most once per fingerprint per day. Run the prompt once by hand and review the result before you schedule it. Each bot repo gets its own scheduled task, or one task loops over a list of repos it was given. The prompt checks the queue before loading any protocol, so an empty queue costs one `gh issue list` call.
