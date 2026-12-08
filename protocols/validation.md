# Universal validation (mandatory for implementation and repair)

## Toolchain
Discover manifests, CI, package scripts, lockfiles, supported targets/features and existing test configuration; validate every relevant component in mixed-language projects with project-configured or equivalent native checks. Do not install every example tool, change dependencies or bypass sandbox permissions; report a missing required tool as a blocker. Non-Rust stacks use their configured build, static checks, lint, format, type checks and tests (e.g. Ruff/Pyright/pytest, ESLint/tsc, clang-tidy/sanitizers, go vet/Staticcheck, .NET analyzers, Gradle checks).

## Rust: mandatory Clippy
From the Cargo workspace (or crate) root: `cargo fmt --all -- --check`, `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --all-targets`; plus doc tests (`cargo test --workspace --doc`), project checks and the supported feature/target matrix (`--all-features` only if features are meant to combine), on the pinned toolchain. Report any flag equivalent used; never silently drop coverage. Clippy is required, not replaced by `cargo check`.
- Fix diagnostics at the root cause. No `#[allow(...)]`, lint overrides or flags to hide failures; no new `unwrap()`/`expect()`/intentional panics as production error handling; do not rewrite legitimate test assertions to avoid panics. Keep justified existing lint config and disclose exceptions or pre-existing out-of-scope warnings.
- Check ownership, borrowing, lifetimes, concurrency, unsafe invariants and error propagation as applicable.
- **CI tests run in debug** (much slower solver/vision code): gate tight wall-clock assertions behind `if !cfg!(debug_assertions)` or use debug-sized budgets, and run `cargo test --locked` in debug locally before tagging a release.

## Android / live E2E
Host solver and humanizer tests plus live emulator/device runs: follow `android-e2e.md` (watchdog, measure real input timing, acceptance). No device means a reported coverage gap, never a pass.

## Strategy
- Baseline before substantial changes; focused checks while working; before completion, applicable build, lint, format, type, unit, integration, runtime, regression and independent solver checks on the final code.
- Confirmed bugs get focused tests (pre-fix failure and post-fix success where practical). Never weaken tests, fake results, swallow diagnostics or suppress warnings.
- Avoid live side effects, secrets exposure, destructive fixtures and unauthorized external calls; prefer isolated tests or dry runs. Never claim E2E verification without the real environment.
- Reuse evidence only while code, dependencies, config, toolchain, environment and inputs are unchanged; never reuse a stale green result.
- Fix in-scope failures; separate pre-existing, environmental and new failures, and report rather than widen scope or alter validation.
- Record exact commands, exit status, revision/diff, test counts and limitations; separate passed, failed, skipped and blocked. A clean build or Clippy run is not proof of algorithmic correctness.

## RTK (optional output filter)
- Rust Token Killer reduces output read, never validation scope. Verify once (`rtk --version`, `rtk gain`) that it is the right tool and supports the exact form; recheck on change. Explicit CLI only: no MCP, hooks, auto-rewrites, `rtk init` or config/install changes without authorization; if an existing hook alters native output, use the client's bypass or report it.
- Absent, incompatible, untrusted or insufficient → run the native command. Never run both forms by default. E.g. `rtk cargo check|clippy|test ...` with identical arguments, cwd, env and selection; `cargo fmt` stays native.
- Preserve exit status; no pipelines that mask failure; never infer a pass from a short or empty summary (test exit forwarding with a controlled failure if unsure).
- Use native output from the start (to a new private, ignored log under `artifacts/validation/`) for solver evidence, assertions, crash traces, security work, coverage, machine-readable reports, benchmarks and REA/cache evidence. Recover filtered runs with `rtk recall HASH` only if available; never blindly rerun side-effectful tests, label any safe rerun separately, and disclose missing evidence.
- No secrets, credentials or private game data through RTK (it may keep local history; review its retention and telemetry settings first). `rtk gain` estimates are not billing savings. Keep RTK out of bot dependencies.

## Check receipts (`tools/bot-kit/run_check.py`, Python 3.9+)
For authorized writes: `python tools/bot-kit/run_check.py --cwd bot --timeout 900 --jobs 2 -- cargo clippy --workspace --all-targets -- -D warnings` runs one command without a shell, logs locally, returns exit/elapsed/timeout/log path and never reruns a failure. `--rtk-verified` (after the RTK checks) filters cargo commands; those logs are not raw. `--inputs <JSON list of workspace-relative files>` hashes those files before and after; a receipt covers only them (none given, no identity claim), never toolchain, environment or full coverage, and never replaces final checks; record tool versions in the ledger. One heavy command at a time; defaults 2 jobs, 900 s (`--jobs 0` keeps env; plan longer budgets). Timeout (124) is a failure, not a pass or unsolvability. Cancellation is best effort (Windows descendants may survive; no CPU/memory caps): check before the next heavy job. Native commands for interactive tasks and audits. Logs stay private, uncommitted, secret-free.
