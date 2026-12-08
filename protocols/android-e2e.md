# Android live E2E: watchdog, input timing, acceptance — on demand

Load with `validation.md` when an Android bot runs against a live emulator or device. Use the project's configured Gradle/build/test tasks and authorized emulator/device checks. Distinguish:
- **Host solver tests:** deterministic, offline rule/puzzle verification.
- **Host humanizer/driver tests:** seeded trajectory, jitter-bound and pacing tests using injected clocks/mocks.
- **Live emulator/ADB tests:** authorized end-to-end runs verifying screen observation, input landing, UI settling and human-like pacing against the running app. With no emulator/device available, report live E2E as a coverage gap, never as passed.

REA findings are evidence for tests, not a substitute for validation; load `android-rea.md` only for authorized APK/app investigation.

## Self-diagnosing live E2E watchdog
Design observability and failure bounding into the runner so stalls surface without manual monitoring:
- **Unbuffered/flushed state logging:** emit state transitions, input mode, solver outcomes and recovery actions to a flushed stream (`eprintln!`/stderr in Rust, `flush=True` in Python) so logs are never trapped in stdout buffers on hang.
- **Hard progress watchdogs:** enforce streak limits *and* wall-clock per-stage / no-progress timeouts (oscillating screens must not reset a wall-clock stall timer indefinitely).
- **Failure-state capture:** on terminal stall or unsolvable/error exit, save the failing screen (`last_stuck.png` / `last_unsolvable.png`) into a configurable artifacts directory (default workspace-relative `artifacts/`, never hardcoded `../artifacts`).
- **Transient ADB auto-reconnect:** reconnect once (`adb connect <target>`) with bounded backoff on transient screencap/shell drops before failing the run.
- **Bounded execution:** always run live E2E sessions under an explicit watchdog/timeout (harness timeout, CLI `--timeout` or `run_check.py --timeout`) so stalls are caught and diagnosed autonomously.
- **Self-recording, not operator screenshots:** wherever the bot does not understand what it sees (unknown screen, low-confidence read, unsolvable state, oracle miss, ad with no known control), save the frame and a context line to `artifacts/unknown/` with an index. Throttle per reason and keep the run going. Diagnose from those files; never ask the user for screenshots. Where the app's config is readable (root), diff it every run and warn when an unvalidated mechanic turns on. Template: `watch.rs`.
- **Foreground by activity, not package:** ads run as activities inside the game's package. Never tap a game control while a non-game activity has focus (`ad-closer.md`).

## Measure real input timing
Planned gesture durations are not evidence. Spawning one process per sample (`input`/`sendevent`) costs ~30–40 ms each and turned a 0.5 s swipe into 3.7 s.
- **Bring-up:** time each available transport and choose by measurement. Above ~5 ms per sample, use a persistent injector or batch the gesture.
- **Live E2E:** log planned vs. wall time for every gesture (`[swipe] WORD planned=480ms wall=484ms`) and fail when wall time exceeds ~1.5× the plan. Check that every gesture registered in the app, and log misses with their context (position in the round, preceding pause, plan).

## Live E2E acceptance (Android bots)
Report each item as passed, failed, or a coverage gap:
- N levels or rounds unattended (agreed with the user), with zero operator input, run under a watchdog timeout.
- At least one ad closed without help for every ad network seen, and no tap on game controls while an ad had focus.
- Gesture timing: median and worst wall time, planned/actual ratio within ~1.5×, and miss rate. Miss rate is reported, not optimised, unless the user asks.
- `artifacts/unknown/` reviewed: each new reason is fixed, has a fixture added, or is listed as a known gap.
- Throughput (levels/h, including ads) and the active input mode and root status.
