---
name: android-rea
description: >-
  Authorized read-only Android APK and exported game data analysis using standalone REA CLI
  and deterministic SHA-256 caching (data/app/game/ and data/data/game/), bring-up feature
  inventory, and the root read-only memory oracle on the user's rooted devices.
---

# Android REA Skill

Read and follow `protocols/android-rea.md` and `ENGINEERING.md` (Android section).
- Keep `data/app/game/` and `data/data/game/` read-only; never register or start REA MCP.
- Use `python tools/bot-kit/game_cache.py status` at start and `snapshot --expect <fp>` after authorized analysis.
- Record versioned, SHA-256-indexed findings in `context/android-analysis.md`.
- Root is first-class: detect it, prefer the read-only data oracle when present, keep a non-root path working.
