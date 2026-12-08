---
name: solver-verification
description: >-
  Independent correctness and validation workflow for puzzle/game bots, including Rust Clippy
  (-D warnings) and normal, boundary, invalid, and unsolvable test cases.
---

# Solver Verification Skill

Read and follow `protocols/solver.md` and `protocols/validation.md`.
- Validate puzzle rules independently of compilation/linting; test normal, difficult, boundary, invalid, and unsolvable cases.
- For Rust, run `cargo fmt --all -- --check`, `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace --all-targets` (using RTK per the `protocols/validation.md` RTK section only if verified).
- Optionally capture revision-linked receipts with `python tools/bot-kit/run_check.py`.
