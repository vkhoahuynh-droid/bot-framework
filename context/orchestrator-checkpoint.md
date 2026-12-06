# Orchestrator checkpoint

Template; no work or session is implied. Orchestrator-owned; update at every completed or blocked task boundary and before recovery. Keep concise and link evidence instead of copying logs. In audit-only mode do not write.

- Current user objective, mode, scope and acceptance criteria:
- Active platform / actual primary session ID (if exposed):
- Actual worker ID, live status and observation time (if exposed):
- Outstanding task ID, last order and pending operation:
- Source root and revision/diff identity:
- Verified decisions, completed task IDs and evidence pointers:
- Pending reviews, constraints and unresolved risks:
- Correction count / failure signature / recovery attempts:
- Next action and validation still required:
- Context observation, if reliable (role, metric, time):
- Context cycle: observed compactions, rotation reason, recovery attempts since progress:
- Rotation pending (yes/no), next safe boundary, and reason for any temporary threshold overrun:
- Reset readiness: pending operations, confirmed inactive worker/commands where required, handoff status:

Before resuming, consult `protocols/context-lifecycle.md`, reconcile native worker liveness and validate relevant evidence. Never create a second active executor.
