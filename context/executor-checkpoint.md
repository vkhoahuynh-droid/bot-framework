# Executor checkpoint

Template; no work or session is implied. Executor-owned; update at every completed or blocked task boundary and before recovery. Keep concise and link evidence instead of copying logs. In audit-only mode do not write.

- Role instructions loaded (EXECUTOR.md and ENGINEERING.md; note changes or reload needed):
- Assigned task ID, objective, allowed paths and acceptance criteria:
- Actual worker ID (if exposed) and last order status:
- Source root and revision/diff identity:
- Confirmed root cause, findings and evidence pointers:
- Changed paths, completed work and incomplete edits:
- Running or interrupted operations (command/status/side effects):
- Actual test/validation commands and results; receipt paths:
- Remaining checks, blockers and next safe step:
- Failure signature / recovery attempts:
- Context observation, if reliable (role, metric, time):
- Context cycle: observed compactions, rotation reason, recovery attempts since progress:
- Rotation pending (yes/no), next safe boundary, and reason for any temporary threshold overrun:
- Reset readiness: pending operations, confirmed inactive worker/commands where required, handoff status:

Return a compact receipt to the orchestrator and wait for the next order. Never spawn a replacement. Follow `protocols/context-lifecycle.md` when resuming.
