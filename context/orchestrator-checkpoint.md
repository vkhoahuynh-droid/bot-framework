# Orchestrator checkpoint

Template; no work or session is implied. Orchestrator-owned. Write only per the ENGINEERING.md checkpoint rule (multi-step work, ≥30% context pressure, blocker, handoff or recovery); never in audit-only mode. Keep concise; link evidence, do not copy logs.

- Objective, mode, scope, acceptance criteria:
- Platform / primary session ID; worker ID, live status, observed at (actual IDs only):
- Outstanding task ID, last order, pending operation:
- Source root and revision/diff identity:
- Verified decisions, completed task IDs, evidence pointers:
- Pending reviews, risks; correction count / failure signature / recovery attempts:
- Next action and validation still required:
- Context (if reliable): metric/time, compactions, rotation pending + next safe boundary, reset readiness (inactive worker/commands confirmed):

Before resuming, follow `protocols/context-lifecycle.md` and reconcile worker liveness. Never create a second active executor.
