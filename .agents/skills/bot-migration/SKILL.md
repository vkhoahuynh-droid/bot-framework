---
name: bot-migration
description: >-
  Migrate a legacy bot from legacy-bot/ (read-only) into bot/ while preserving rule parity,
  validation coverage, and independent solver verification.
---

# Bot Migration Skill

Read and follow `protocols/migration.md`, `protocols/modes.md` (Root-cause repair / Cleanup), and `protocols/validation.md`.
- Keep `legacy-bot/` strictly read-only; write only to `bot/`.
- Verify capability parity, solver correctness, and standalone execution without relying on legacy source paths.
