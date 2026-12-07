# Universal validation (mandatory for implementation and repair)

## Select the actual toolchain

Discover manifests, CI, package scripts, lockfiles, supported targets/features, and existing test configuration. Validate relevant components in mixed-language projects. Prefer project-configured tools and equivalent native checks. Do not install every example tool, change dependencies, or bypass sandbox permissions. If a required tool is missing, use the authorized setup procedure or report the blocker.

## Token-efficient execution with optional RTK

Consult `rtk.md` once for build/lint/test execution when RTK is available or requested. Verify the correct Rust Token Killer executable and supported command forms. Prefer its filters for routine diagnostics, with native fallback. The validation commands below define required coverage, regardless of whether RTK is used. Do not run both forms automatically: use native output when RTK is absent, incompatible, untrusted, or insufficient. Never filter solver evidence, structured test results, or measurements when exact data matters. Preserve exit status and raw diagnostic access.

## Rust: mandatory Clippy

For Rust components, run from the appropriate Cargo workspace (or standalone crate):

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

When RTK is verified and supports these commands, the equivalent preferred execution is:

```sh
cargo fmt --all -- --check
rtk cargo check --workspace --all-targets
rtk cargo clippy --workspace --all-targets -- -D warnings
rtk cargo test --workspace --all-targets
```

If RTK is unavailable or unreliable, run the corresponding native commands above. A filtered success summary alone is not sufficient when exit status or coverage is unclear.

Also run applicable documentation tests (`cargo test --workspace --doc` where supported), project-specific checks, and supported feature/target combinations. Use `--all-features` only if those features are intended to work together; otherwise validate the supported matrix. Use the repository's pinned toolchain and required build environment. If a flag is incompatible, use and report the appropriate equivalent without silently dropping coverage. Clippy is required, not replaced by cargo check.

- Fix compiler diagnostics and Clippy warnings at their root cause. Do not add `#[allow(...)]`, lint overrides or compiler flags to hide failures. Do not introduce `unwrap()`, `expect()` or intentional panics in production code as error handling; use proper propagation or explicit handling. Do not rewrite legitimate existing test assertions just to eliminate panics.
- Preserve existing justified lint configuration; disclose relevant exceptions or pre-existing out-of-scope warnings rather than claiming a clean unrestricted run.
- Check ownership, borrowing, lifetimes, concurrency, unsafe invariants and error propagation as applicable.
- **CI runs tests in debug:** Release workflows run `cargo test` in debug mode (unoptimized), where solver/vision code is much slower than `--release`. Gate tight wall-clock timing assertions behind `if !cfg!(debug_assertions)` (or use debug-sized budgets), and run `cargo test --locked` in debug locally before tagging a release.

## Other stacks (examples, not mandatory installations)

| Stack | Discover configured equivalents |
| --- | --- |
| Python | Ruff, Pyright/Mypy, pytest, project build |
| JS/TS | package scripts, ESLint, formatter, TypeScript check, test runner |
| C/C++ | configured build, compiler warnings, clang-tidy, tests, sanitizers |
| Go | gofmt, go vet, go test, Staticcheck |
| C#/.NET | dotnet build/test, configured analyzers |
| Java/Kotlin | Maven/Gradle checks, configured static analysis and tests |
| Other | native build, static checks, lint, format and tests |

## Android app & emulator integration (when applicable)

Use the project's configured Gradle/build/test tasks and authorized emulator/device checks as applicable. Distinguish:
- **Host solver tests:** deterministic, offline rule/puzzle verification.
- **Host humanizer/driver tests:** seeded trajectory, jitter-bound, and pacing tests using injected clocks/mocks.
- **Live emulator/ADB tests:** authorized end-to-end runs verifying screen observation, input landing, UI settling, and human-like pacing against the running app. If no emulator/device is available, report live E2E verification as a coverage gap rather than claiming it passed.

### Self-diagnosing live E2E watchdog
For live emulator/device runners, design observability and failure bounding into the runner so stalls surface automatically without manual monitoring:
- **Unbuffered/flushed state logging:** Emit concise state transitions, input mode, solver outcomes, and recovery actions to an unbuffered/flushed stream (e.g., `eprintln!` / `stderr` in Rust, `flush=True` in Python) so live logs are never trapped in stdout buffers on hang.
- **Hard progress watchdogs:** Enforce both streak limits *and* wall-clock per-stage / no-progress timeouts (oscillating screens must not reset a wall-clock stall timer indefinitely).
- **Failure-state artifact capture:** On terminal stall or unsolvable/error exit, automatically capture the failing screen (e.g., `last_stuck.png` / `last_unsolvable.png`) into a configurable artifacts directory (defaulting to workspace-relative `artifacts/`, never hardcoded `../artifacts`).
- **Transient ADB auto-reconnect:** Reconnect once (`adb connect <target>`) with bounded backoff on transient screencap/shell drops before failing the run.
- **Bounded background execution:** Always run live E2E sessions with an explicit watchdog/timeout (harness notification/timeout parameter where supported, or CLI `--timeout` / `run_check.py --timeout`) so the agent catches and diagnoses stalls autonomously.
- **Self-recording, not operator screenshots:** At every point where the bot does not understand what it sees (unknown screen, low-confidence read, unsolvable state, oracle miss, ad with no known control), save the frame and a context line to `artifacts/unknown/` with an index. Throttle per reason and keep the run going. Diagnose from those files; never ask the user for screenshots. Where the app's config is readable (root), diff it every run and warn when an unvalidated mechanic turns on. Template: `watch.rs`.
- **Foreground by activity, not package:** Ads run as activities inside the game's package. Never tap a game control while a non-game activity has focus. See `solver.md` (Ads).

### Measure real input timing
Planned gesture durations are not evidence. Spawning one process per sample (`input`/`sendevent`) costs ~30–40 ms each and turned a 0.5 s swipe into 3.7 s.
- **Bring-up:** time each available transport and choose by measurement. Above ~5 ms per sample, use a persistent injector or batch the gesture.
- **Live E2E:** log planned vs. wall time for every gesture (`[swipe] WORD planned=480ms wall=484ms`) and fail when the wall time exceeds ~1.5× the plan. Check that every gesture registered in the app, and log misses with their context (position in the round, preceding pause, plan).

### Live E2E acceptance (Android bots)
Report each item as passed, failed, or a coverage gap:
- N levels or rounds unattended (agreed with the user), with zero operator input, run under a watchdog timeout.
- At least one ad closed without help for every ad network seen, and no tap on game controls while an ad had focus.
- Gesture timing: median and worst wall time, planned/actual ratio within ~1.5×, and miss rate. Miss rate is reported, not optimised, unless the user asks.
- `artifacts/unknown/` reviewed: each new reason is fixed, has a fixture added, or is listed as a known gap.
- Throughput (levels/h, including ads) and the active input mode and root status.

REA findings are evidence for tests, not a substitute for validation. See `android-rea.md` only for tasks requiring authorized APK/app investigation.

## Validation strategy

- Establish baseline before substantial changes. During work, use focused checks for rapid feedback. Before completion, run applicable broader build, lint, format, type, unit, integration, runtime and regression checks. Include functional and independent solver verification where relevant.
- For confirmed bugs, add focused tests; demonstrate pre-fix failure and post-fix success where practical. Never weaken tests, fake results, swallow diagnostics or suppress warnings to pass.
- Avoid live side effects, secrets exposure, destructive fixtures or unauthorized external calls. Use isolated tests or dry runs where possible. Do not claim end-to-end verification if the actual environment was unavailable.
- Reuse prior evidence only if relevant code, dependencies, configuration, toolchain, environment and test inputs remain valid. A change invalidates affected results. Run fresh relevant final checks for the resulting code; do not reuse a stale green result.
- Fix actionable failures in scope. Distinguish pre-existing unrelated failures, environmental blockers and newly introduced failures. Report rather than silently widening scope or altering validation.
- Record exact commands, status/exit result, relevant revision or diff, test counts where available, and limitations. Separate executed/passed, executed/failed, skipped and blocked. A clean build or Clippy run is not proof of algorithmic correctness.

## Adaptive check receipts (optional helper, Python 3.9+)
For authorized writes, `tools/bot-kit/run_check.py` runs a single command without shell pipelines, captures its output locally and returns a small receipt with exit status, elapsed time, timeout and log path. Example from workspace root (adjust cwd to actual bot root):

```sh
python tools/bot-kit/run_check.py --cwd bot --timeout 900 --jobs 2 -- cargo clippy --workspace --all-targets -- -D warnings
```

Use `--rtk-verified` only after verifying the installed RTK version supports the exact command and preserves arguments and status. The helper chooses RTK for cargo check/clippy/test/build if present; native otherwise. It never reruns a failed check automatically. Other RTK-supported commands can still be invoked explicitly according to rtk.md. RTK logs are filtered, not raw; use native mode from the start when raw evidence matters. Never claim raw output is retained for RTK unless actually recovered. Keep logs private and out of commits; no credentials or secrets in arguments or inputs.

Optional `--inputs context/check-inputs.json` accepts a JSON array of workspace-relative **files** selected for the check (source, manifests, lockfiles, configs, fixtures). The helper hashes the declared paths before and after execution, records identity and detects changes. A receipt only covers those declared paths; it does not attest complete coverage, unchanged external dependencies, toolchain or environment. The orchestrator checks those separately and reruns applicable final checks on final code. Include tool/version and any environment identifiers in the ledger. Never use a receipt to skip required final verification. No inputs means no content identity claim.

One heavy command at a time. Default 2 Cargo jobs and 900 seconds; use `--jobs 0` to retain environment settings or choose an appropriate higher budget if necessary. Timeout is a failure (124), not unsolvability or pass. POSIX process-group cancellation is best effort; detached subprocesses and Windows descendants may survive and must be checked before launching another heavy job. CPU/memory caps for other tools are provider-specific and not enforced by this helper. Use native commands for interactive tasks and read-only audits. No production dependencies are added.
