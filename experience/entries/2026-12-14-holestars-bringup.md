# Experience entry: holestars-bringup-recon

- Date: 2026-12-13
- Bot/game: Hole Stars (com.moonactive.holestars)
- Stack/platform: Rust (rust-android template, planned); Claude Code orchestrator+executor on Windows host; MuMu x86_64 emulator with Houdini ARM translation
- Mode: Development (new bot bring-up T1-T15, released v0.1.0-beta.2)
- Kit version/commit: bot kit install 87f176a (framework d6ee616); ad-closer pinned to ad-closer-v0.3.2
- Summary: Bring-up of an arm64-only Unity IL2CPP game to beta (read-only memory oracle, 26 straight phone wins); friction from a missing executor shell, a REA provider mismatch, a first-launch crash under translation, slow screenshot analysis, and stale context docs.

## What worked well
- `apk_recon.py` plus an IL2CPP metadata symbol scan gave the engine, ad SDK and popup/mechanic inventory without REA decompilation.
- Checking `/sdcard/Android/data/<pkg>/files/` found plaintext level and config JSON, readable without root. It gave level layouts and the item catalog; live hole/item state still needed a read-only memory oracle.
- Redacted copies of prefs and config, plus a secret scan of the snapshot before review.

## Friction, gaps & failures
- [agent-tools] The Claude Code executor definition listed `Bash` but not `PowerShell`. On the Windows host the executor had no command tool, so T1 was blocked. A session restart was then needed to reload the definition. The same goes for model changes, which apply only to newly spawned workers. (target: templates/ .claude/agents/executor.md + tools/bot-kit/install_kit.py)
- [recon-vision] Live recon was slow: the model viewed full-resolution 1080x2388 PNGs (1-2 MB each) directly, took one tool round trip per tap/capture/look, re-viewed identical frames (10 identical frames during the relaunch test) and polled with the model during timer and load waits; Pillow was not installed and the kit has no capture helper. (target: tools/bot-kit/ + protocols/android-e2e.md)
- [rea] REA CLI 7.0.0 expects jadx-headless-mcp 0.8.0, but the installed provider was 0.7.1, so `inspect-android-package` failed. No preflight caught the mismatch. (target: protocols/android-rea.md)
- [android-runtime] An arm64-only Unity IL2CPP game under MuMu libnb/Houdini 12 SIGABRTs ("stack corruption detected", near Crashlytics native init) or hangs on the splash on the first launch after install or `pm clear`; a force-stop and relaunch works; the recon checklist has no ABI/translation check. (target: protocols/android-rea.md)
- [recon-data] The recon checklist only points at `/data/data/<pkg>/` (root). It misses app-specific external storage (`/sdcard/Android/data/<pkg>/files/`), where this game caches plaintext levels and config. (target: protocols/android-rea.md)
- [orchestration] With `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=1`, the orchestrator cannot use the web-fetch helper while the executor runs, so web research is limited to WebSearch snippets. (target: protocols/orchestration.md)

- [recon-privacy] Splash and loading screenshots showed the on-screen Player ID. Nothing in recon flagged it until late, and the executor had to black out frames afterwards. (target: protocols/android-rea.md)
- [context-drift] `context/state.md` stayed at T9 ("uncommitted bot/, T10 pending") while the orchestrator checkpoint and task ledger moved on to T15 and a published release; `architecture.md`/`known-issues.md` stayed unpopulated templates and `bot/README.md` still listed pruned modules. Found only by a later audit. (target: protocols/context-lifecycle.md)
- [recon-scope] Manual T3 play took about 67 minutes and 332 tool calls but only reached level 2. Hand-driving a continuous-control game through adb is a poor way to explore deep content. (target: protocols/android-rea.md)

## Workarounds used
- Added `PowerShell` to `.claude/agents/executor.md` and restarted the session.
- Mid-task instruction: view 540 px JPEG copies or crops made with .NET System.Drawing, multiply coordinates by 2, skip frames whose hash is unchanged, and poll waits in a script loop.
- Installed jadx-headless-mcp 0.8.0 (SHA-256 verified) outside the repo and repointed `REA_JADX_MCP_JAR`.
- Bot rule: if the splash is frozen for more than 180 s, force-stop and relaunch (never force-stop a loaded game).

## Proposed framework improvements
- [agent-tools] The executor agent template lists both `Bash` and `PowerShell`. `install_kit.py`, or the Claude Code bring-up preflight, checks that the worker has a command tool on the host OS before the first order. Document that model or tool edits need a fresh spawn. (target: templates/ .claude/agents/executor.md) (status: proposed)
- [recon-vision] Add a stdlib or host-native `screen_capture` helper (HoleStars `tools/hs_capture.ps1` is a working prototype): capture with `exec-out screencap -p`; downscale or crop for model viewing (1/2-scale JPEG/PNG copy, full-resolution original kept as evidence); hash-dedupe consecutive frames; `wait-until-changed` / `wait-until-stable` polling with a timeout; an `act-then-capture` batch (tap or drag, wait, capture). In android-e2e.md, require model viewing of downscaled frames only. The same code seeds the bot's stuck-screen detection. (target: tools/bot-kit/screen_capture.py + protocols/android-e2e.md) (status: proposed)
- [rea] Add a REA preflight to android-rea.md: `rea --version` plus a provider version check against the expected matrix, and pin the compatible jadx-headless-mcp version per REA release. (target: protocols/android-rea.md) (status: proposed)
- [android-runtime] Recon step: check the APK ABIs against the device `ro.product.cpu.abilist` and native bridge (`ro.dalvik.vm.native.bridge`, libnb/houdini). Warn that translated arm64 Unity games may crash on first launch, and recommend a relaunch-on-hang rule in the bot's recovery. (target: protocols/android-rea.md) (status: proposed)
- [recon-data] Add `/sdcard/Android/data/<pkg>/files/` (no root needed) to the recon and root-config steps. Snapshot it redacted, like prefs. (target: protocols/android-rea.md) (status: proposed)
- [recon-privacy] Add a step to the recon checklist: find screens that show account or player IDs (splash, settings, support) and mask that region during capture. (target: protocols/android-rea.md) (status: proposed)
- [recon-scope] For continuous-control games, cap manual live recon to the first win and lose flows plus calibration. Build a minimal closed-loop bot early and let it reach deeper content, rather than playing by hand. (target: protocols/android-rea.md) (status: proposed)
- [context-drift] At each task close (and before a release), refresh `state.md` and `known-issues.md` from the checkpoint, or make `state.md` a pointer to the checkpoint so there is one source of truth; add a release checklist item for README/module tables. (target: protocols/context-lifecycle.md) (status: proposed)
- [orchestration] Note that the orchestrator should do web research before spawning or after the executor finishes, or rely on WebSearch only while a worker is running. (target: protocols/orchestration.md) (status: proposed)
- [architecture-hybrid] For rooted Android Unity IL2CPP action/physics games (dynamic themes, camera zoom, physics-scattered entities), document a standard **hybrid read-only IL2CPP memory oracle + plaintext config + color-dynamic UI vision** pattern: recover read-only field/static offsets from `global-metadata.dat` + `libil2cpp.so` to read live player/entity poses and state from `/proc/<pid>/mem` (zero drift, zero theme/color fragility, strictly read-only without hooks), combine with plaintext `/sdcard` config/level JSON when available, and use color-dynamic vision for UI states, popups, and ads. (target: protocols/android-rea.md + protocols/android-e2e.md) (status: proposed)
- [il2cpp-memory-offsets] Add a reusable **read-only IL2CPP memory offset workflow & helper** to the framework: extract class/field/static offsets from `global-metadata.dat` + `libil2cpp.so`, locate runtime `Il2CppClass`/singleton/instance pointers and read live structs via root `/proc/<pid>/mem` (handling arm64/Houdini address layouts), and pin/verify offsets against the APK/libil2cpp BuildId so updates fail loudly instead of reading garbage. (target: tools/bot-kit/ + protocols/android-rea.md) (status: proposed)
- [vision-color-dynamic] Require **color-dynamic** vision by default in Android bot guidelines: avoid hardcoded RGB/HSV thresholds for surfaces, items, or themed UI that vary across levels/themes/lighting; prefer adaptive background estimation, local contrast/chroma deviation, structural/shape cues, or per-level calibration. (target: protocols/android-e2e.md) (status: proposed)
