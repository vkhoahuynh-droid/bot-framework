# Executor checkpoint

Template; no work or session is implied. Executor-owned. Write only per the ENGINEERING.md checkpoint rule (multi-step work, ≥30% context pressure, blocker, handoff or recovery); never in audit-only mode. Keep concise; link evidence, do not copy logs.

- Role files loaded (EXECUTOR.md, ENGINEERING.md; reload needed?):
- Task ID, objective, allowed paths, acceptance criteria; worker ID and last order status:
- Source root and revision/diff identity:
- Root cause, findings, evidence pointers:
- Changed paths, completed work, incomplete edits:
- Running/interrupted operations (command, status, side effects):
- Validation commands and results; receipt paths:
- Remaining checks, blockers, next safe step; failure signature / recovery attempts:
- Context (if reliable): metric/time, compactions, rotation pending + next safe boundary, reset readiness:

Return a compact receipt and wait for the next order. Never spawn a replacement. Follow `protocols/context-lifecycle.md` when resuming.
