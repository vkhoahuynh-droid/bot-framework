# Context lifecycle, rotation and safe recovery

Use this protocol at task boundaries, context pressure, compaction, reset or handoff. Keep the selected model/effort and one-executor rule unchanged. This is an advisory workflow, not an executable background monitor, context cap or extra agent.

## Cooperative safe-point rotation (both roles)

Observe the native meter or warning for the affected session if exposed (percentages mean occupied usable context, not subscription usage). Never infer the worker's percentage from the planner's meter or invent a reading. Take the highest applicable action at the next safe boundary.

| Context used | Action |
| --- | --- |
| Below 30% | Focused work; checkpoint only multi-step work at task boundaries, blockers and handoffs (skip trivial single-step tasks). |
| 30%–39% | Update the affected role checkpoint at the next safe opportunity. |
| 40%–49% | Mark compaction pending; checkpoint and use one native compaction at a safe opportunity if useful. If already compacted in this cycle, prepare a fresh session when pressure returns. |
| 50%–59% | Mark fresh-context rotation pending. Finish current bounded work (or reach a consistent checkpoint), then checkpoint and rotate before starting another substantial task. |
| 60% or above | Prioritize pending recovery at the next safe boundary. Finish/checkpoint active work first (no hard stop at 60%); do not assign a new substantial task while rotation is pending. |

**Rules:**
- Allow at most one deliberately requested compaction per cycle before preferring rotation (count observable automatic compactions too). A fresh context starts a new cycle, not a new task or correction budget.
- Never interrupt active writes, builds, tests, analysis or migrations solely due to a threshold; reach a consistent checkpoint first. Cancel only for user request, actual platform limits, or safety.
- Without a reliable meter, checkpoint at multi-step task boundaries, on blockers, before large analysis/handoff, and at native warnings. If a required control is unavailable, report the limitation and ask the user to reset at a safe boundary.

## Ownership and checkpoints

- **Orchestrator** owns `context/orchestrator-checkpoint.md`, `context/orchestration-state.json`, and acceptance decisions. Record pending orders, scope, correction attempts, worker ID/status, observed context/compactions, and next decision.
- **Executor** owns `context/executor-checkpoint.md`. Record task ID, progress, changed files, root cause, evidence pointers, commands/status, unfinished operations, observed context/compactions, and next step. Notify the orchestrator when rotation is pending and wait for recovery; never spawn a replacement.
- Checkpoint per the `ENGINEERING.md` rule (multi-step work, ≥30% pressure, blockers, handoffs and recovery; not trivial single-step tasks); replace stale sections rather than appending indefinitely. In read-only audit mode, keep checkpoints in conversation and request permission before writing files.

## Rotate only the affected role

### Executor only
1. Let the executor finish its current bounded task or reach a safe checkpoint, send its concise receipt, and save `context/executor-checkpoint.md`. Defer new substantial orders.
2. Use a native worker-specific reset if supported and it clears history; otherwise retire/close the old worker and verify it has no running writes or commands before spawning a single replacement (`idle` alone is not proof). If liveness cannot be verified, report a blocker.
3. Record old/new IDs and rotation reason; send the replacement only the current task, relevant checkpoint/evidence, and constraints.

### Orchestrator only, or both roles
1. Mark primary rotation pending, defer new substantial delegation, and let outstanding bounded work reach a safe checkpoint. Save both role checkpoints (preserving unfinished work, correction counts, and validation status).
2. Close/stop the old worker and confirm it and background commands are inactive before declaring reset readiness.
3. Proactively notify the user when manual primary reset is needed (state context pressure if known, checkpoint status, confirmed inactive worker/commands, and next action). Ask the user to run `/clear` or `/new` (or open a new conversation) and then use `RESUME-PROMPT.txt`. Do not shell-execute slash commands or launch a second manager.
4. In the new session, follow `RESUME-PROMPT.txt`: reconcile old worker/session state before spawning at most one executor. If both roles were pressured, recover primary first, then executor.

## Native client guidance
- **Codex:** `/status`, `/compact`, `/new` or `/clear` where supported; retire/replace workers via native controls if no worker-specific reset exists.
- **Claude Code:** `/context`, `/compact`, `/clear` in supporting clients. Main slash commands need not affect subagents; retire before replacing. Do not confuse `SendMessage`/resume with a fresh context.
- **Antigravity:** Planner/executor may share one conversation lifecycle; checkpoint both roles and rotate the native conversation if independent reset is not exposed.
- Controls vary by version/surface—confirm in the installed client (`https://developers.openai.com/codex/`, `https://code.claude.com/docs/en/commands`, `https://code.claude.com/docs/en/sub-agents`, `https://antigravity.google/docs/`).

## Resume and verification
1. Reload `ENGINEERING.md`, affected role instructions (`AGENTS.md` + `protocols/orchestration.md` for orchestrator; `EXECUTOR.md` for executor), the relevant role checkpoint, current task ledger entry, and only required evidence. Do not reload full transcripts.
2. Verify source root/revision or diff, artifact hashes, tool/config identity, and live worker status (a saved ID is a hint, not a lock). Revalidate stale evidence and run final checks on final code.
3. If one compaction is ineffective, rotate. If two recovery attempts yield no progress, reassess inputs or ask the user—no reset loops or automatic model escalation. Preserve correction counts across rotations.
