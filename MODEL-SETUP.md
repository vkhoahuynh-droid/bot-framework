# Platform launch and model recommendations (2026-11-26)

Choose ONE platform for a workspace at a time. The included configuration assumes current clients; merge existing settings and verify supported options, model entitlements and project trust before launching. The kit installs nothing globally and cannot guarantee third-party session behavior. Do not launch parallel sessions or use elevated permissions to bypass safety controls.

| Platform | Planner / orchestrator | Executor |
| --- | --- | --- |
| Codex | GPT-6.2 Sol (Medium) | GPT-6.2 Sol (Low) |
| Claude Code | Opus alias (Medium) | Sonnet alias (Medium) |
| Antigravity | Gemini 4 Neon (Medium) | Gemini 4 Hydrogen (native/default effort) |

## Codex
Open the workspace root and launch `codex`. Project `.codex/config.toml` selects the models and limits open worker threads to one. Trust the project only after inspecting the configuration. Use Sol Medium for planning/review and Sol Low for execution. Do not raise reasoning effort automatically; report any need for a change and obtain user approval. If a model is unavailable report it and obtain user approval before selecting an equivalent or changing the worker file. Avoid Ultra (may launch workers). Older clients may require the documented legacy `agents.max_threads = 1` alias; use one key, not both. No verified separate depth setting is assumed; worker policy forbids nesting. Check client docs for your version. Do not silently run without the cap.

## Claude Code
From workspace root run `claude --agent orchestrator`. Its `Agent(executor)` allowlist limits available worker types; the executor lacks `Agent`. Project `.claude/settings.json` omits a forced top-level `"agent"` default so delegated Claude Code sessions in cross-provider hosts (such as T3 Code) are not hijacked into the orchestrator role, while still enforcing all concurrency, spawn-depth, teams, and fork env caps (`check_config.py` accepts either omitted `"agent"` or `"agent": "orchestrator"` for standalone workspaces that opt in). Requires v2.1.217+ for the cap, use a current version for all features. Model aliases track current supported Opus/Sonnet. Keep Opus Medium for the orchestrator and Sonnet Medium for the executor. Obtain user approval before changing either model or effort. Do not set a global effort env override if you want distinct role efforts. Check agent type and effective settings; avoid manual forks, Ultracode and extra sessions. SendMessage resume paths can bypass concurrency checks, so wait before sending.

## Antigravity
Select native Orchestrator in the model picker. In the app: Settings > Models > Orchestrator Settings, choose Gemini 4 Neon Medium as planner and Gemini 4 Hydrogen as executor. Leave Hydrogen at the native/default effort (no separate executor effort was requested). CLI: `/model` and select Orchestrator (Neon) with Medium planner effort where exposed; the native pairing manages the handoff. Do not substitute Carbon or another model without user approval. These settings are selected in Antigravity, not applied automatically by the ZIP. Enterprise can have fixed Carbon/ Hydrogen settings. No custom worker file or manual executor ID is used. Availability depends on plan and client. If native mode is unavailable, report single-agent fallback.

## T3 Code (Cross-Provider Host)
When running inside T3 Code with an explicit user-approved cross-provider pairing (for example, Antigravity as Planner/Orchestrator delegating one `delegate_task` Executor child on Claude Code or Codex):
- Keep the exact same **1 orchestrator + at most 1 active executor** ceiling with zero nested subagents. The delegated child operates strictly as **Executor** (bootstrapped with workspace root, `EXECUTOR.md`, and `ENGINEERING.md`), never as an orchestrator.
- **`.claude/settings.json` trap:** Never leave `"agent": "orchestrator"` in `.claude/settings.json` when delegating to a `claudeAgent` child; otherwise Claude Code auto-loads `.claude/agents/orchestrator.md`, attempts to spawn a nested `Agent(executor)`, and can break shell/file tool execution.
- **Preflight check:** Before delegating implementation work to a cross-provider child, verify `.claude/settings.json` has no forced `"agent": "orchestrator"` and confirm the child runtime mode provides working shell/file tools (e.g., via a minimal read-only/echo preflight when unsure) rather than discovering missing tools mid-build.

## Usage and limitations
One active worker is a concurrency ceiling, not a token cap or a lifetime spawn cap. Native limits apply only to supported clients/sessions; role instructions and live-ID checks cover sequential reuse and nested delegation. No additional resident REA MCP schemas are added; disable any existing REA MCP registration manually. No extra agent for reviews. REA CLI and mandatory Clippy are preserved; adaptive cache and check helpers are optional. No live client sessions, paid models, REA or RTK were exercised in the packaging environment. Source links checked for configuration and model selection:
- https://developers.openai.com/codex/config-reference
- https://developers.openai.com/codex/subagents
- https://developers.openai.com/codex/models
- https://code.claude.com/docs/en/sub-agents
- https://code.claude.com/docs/en/env-vars
- https://code.claude.com/docs/en/model-config
- https://antigravity.google/docs/models

Static preflight: `python tools/bot-kit/check_config.py` (Python 3.11+). Before real work, check effective settings and the native agent controls in a trusted project session. Confirm one executor can be created, resumed by ID, and no additional worker is launched. Use a harmless read-only task for the smoke test; do not test by starting a second worker if the cap is uncertain. If configuration is not recognized, stop delegation and report the single-agent fallback. This is not an automated live orchestration test.

## Role instructions
The primary agent uses AGENTS.md, ENGINEERING.md and protocols/orchestration.md. The Codex and Claude executor adapters point to EXECUTOR.md and ENGINEERING.md. Antigravity uses its native handoff; no new custom worker is introduced. Automatic AGENTS.md injection may still occur for workers. Separate files are a workflow optimization, not a permission boundary.
