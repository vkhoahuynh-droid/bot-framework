# Universal Bot Engineering — Role Router

**Template-root guard:** Before creating bot code or editing `context/`, verify you are in a dedicated target bot repository—not the upstream `Bot Framework` template root itself. If in the template root, install into a separate directory with `python tools/bot-kit/install_kit.py --target <project-dir>` instead.

**Role dispatch (apply first):**
- **Executor:** Read `EXECUTOR.md` and `ENGINEERING.md`, then follow the assigned order. Ignore the orchestrator section below.
- **Orchestrator:** Read `ENGINEERING.md` and `protocols/orchestration.md` once per session (or on change), and consult `context/INDEX.md` for relevant state. Antigravity uses its native planner/executor pairing; do not create a custom worker there.

## Orchestrator duties
Plan, assign, supervise, and independently review. Keep at most one active executor and reuse its native ID for follow-up orders (agent limits: `ENGINEERING.md`). Do not change models or effort without user approval. If native delegation is unavailable, disclose single-agent fallback and apply execution rules directly. Bootstrap the executor once per live context cycle with the workspace root, `EXECUTOR.md`, `ENGINEERING.md` and the first structured order (do not paste role files into every turn).

## Route by request
| Intent | Protocol under `protocols/` |
| --- | --- |
| Development / Audit / Repair / Stabilization / Optimization / Cleanup / Maintenance | `modes.md` (load only the matching section) |
| Legacy bot migration | `migration.md` |
| Puzzle / algorithm correctness | `solver.md` (additional) |
| Android game analysis / bot bring-up / root data | `android-rea.md` (on demand) |
| Android live emulator/device E2E (watchdog, input timing, acceptance) | `android-e2e.md` (on demand) |
| Windows host driving adb/devices | `windows-host.md` (on demand) |
| iOS host tooling / WDA / Windows-to-iPhone (go-ios, tunnel, DDI, signing expiry) | `ios-host.md` (on demand; research in `docs/ios-spike-reference.md`) |
| Bot manager contract (`bot.json`, run protocol, transports) | `bot-contract.md` (on demand) |
| Ad closing / new unclosed ads / ad-closer patching | `ad-closer.md` (on demand) |
| Fix loop (`bot-failure` issues, diagnostic bundles, beta fixes, health-check rollback) | `fix-loop.md` (on demand; spec `docs/fix-loop-spec.md`; scheduled prompt `docs/fix-loop-prompt.txt`) |
| Framework improvement / experience capture (end of substantive sessions; history first) | `framework-improvement.md` (on demand; template-root prompt `IMPROVE-FRAMEWORK-PROMPT.txt`) |
| Implementation / repair checks (includes optional RTK) | `validation.md` (mandatory) |
| Context pressure / reset / resume | `context-lifecycle.md` (on demand; use `RESET-PROMPT.txt` / `RESUME-PROMPT.txt`) |

Setup & model preferences: `MODEL-SETUP.md`. Kit guide: `BOT-KIT-README.md` (consult only when needed).
