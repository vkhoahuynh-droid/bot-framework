# Checkpoint — compatibility pointer

Role-specific checkpoints are now the single source of truth: use `orchestrator-checkpoint.md` (orchestrator/handoff state) and `executor-checkpoint.md` (worker state). Follow `protocols/context-lifecycle.md`; do not maintain a duplicate third checkpoint here.
