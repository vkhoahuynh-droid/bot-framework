# Operating modes

Select and load only the section matching the authorized task. Combine with `validation.md` for any code changes, and `solver.md` for puzzle/algorithm work.

## Development
- Discover manifests, runtime, entry points, tests, interfaces, and architecture. For a new bot, establish purpose, inputs, outputs, rules, failure behavior, and acceptance criteria; follow user stack requirements.
- Choose the smallest coherent implementation using existing conventions and standard libraries; justify new dependencies. Keep config and secrets separate.
- Preserve public contracts, storage compatibility, and working behavior; implement only the requested feature (no speculative extensions).
- Make state ownership, error handling, resource lifetimes, and termination explicit; validate boundaries. Implement in reviewable steps with tests for expected behavior, failures, and boundaries. Clarify material unknowns rather than inventing behavior.
- After a substantive session (e.g. a new bot), optionally capture an experience entry per `framework-improvement.md`.

## Audit (read-only unless another mode authorizes edits)
- Establish intended behavior from requirements, tests, code, and logs. Map entry points, trust boundaries, state owners, data flows, and lifecycle; cover all major components for full audits and report coverage gaps.
- Check for logic errors, regressions, invalid assumptions, broken I/O, boundary cases, stale/corrupted state, races, deadlocks, infinite loops, invalid caches, retry failures, resource leaks, unsafe practices, broken integrations, duplicates, and dead complexity.
- Run only safe, non-mutating diagnostics; note checks that cannot safely run.
- Trace issues to root causes; separate confirmed defects from suspected issues and improvements with file/symbol refs, reproduction/evidence, expected vs actual, impact, proposed repair, and priority. Do not edit files or notes in audit-only mode, including experience entries.

## Root-cause repair
1. Reproduce or establish credible defect evidence, expected behavior, and baseline checks.
2. Trace failure through state, callers, dependencies, and shared paths; distinguish cause from symptom and check sibling paths.
3. Briefly state findings and plan, then apply the smallest complete fix preserving intended behavior and unrelated work.
4. Replace/consolidate conflicting logic rather than layering workarounds; remove obsolete code only when superseded.
5. Add focused regression tests (demonstrate pre-fix failure and post-fix pass where practical) and test failure/adjacent paths.
- Never bypass failures with arbitrary defaults, sleeps, retries, suppressed diagnostics, or weakened tests; clarify uncertain contracts.

## Stabilization
Freeze feature development; prioritize reliability over new capabilities.
- Establish baseline failures and critical workflows; check initialization, state ownership, sync, cache invalidation, repeated runs, reset, retry, recovery, cancellation, timeout, and termination.
- Confirm invalid inputs/failures do not corrupt state or report false success; keep retries bounded and idempotent.
- Test intermittent failures with seeds or repeated runs; never hide races with arbitrary sleeps. Avoid rewrites/optimizations unless evidenced as a stability fix.
- Report verified behavior, remaining failures, and coverage limits; one green run is not universal stability.

## Optimization
- Define the metric/workload and capture a reproducible baseline (inputs, config, environment, seeds).
- Profile/measure actual bottlenecks (redundant work, data structures, caching, complexity, lifetimes); pick the simplest effective fix.
- Preserve rules, outputs, contracts, reliability, and search completeness/optimality unless authorized. Avoid speculative micro-optimizations or unbounded caches.
- Remeasure under comparable conditions and report variability/tradeoffs (unmeasured changes are unverified). Reject gains that break correctness.

## Cleanup
- Locate duplicated logic, conflicting paths, obsolete code, unused deps, dead code, and unnecessary abstraction via references, config, tests, and entry points.
- Verify code is truly unused (check dynamic registration, feature flags, plugins, reflection, generated callers, public APIs).
- Consolidate equivalent logic into one authoritative path; preserve intentional differences. Never drop tests, compatibility, or error handling just to cut lines. Avoid broad formatting churn.

## Full maintenance
Freeze new features unless requested; coordinates the modes above without duplicating them:
1. Discover structure, stack, working tree, and baseline diagnostics.
2. Run **Audit** (read-only investigation) to list confirmed defects, duplicates, root causes, impact, and proposed fixes before editing.
3. Run **Root-cause repair** for confirmed defects and **Stabilization** for reliability; apply `solver.md` when relevant.
4. Run **Cleanup** for justified simplification and **Optimization** only for measured, scoped bottlenecks.
5. Run targeted checks as fixes land, final `validation.md` checks, and inspect the final diff. Stop once scoped actionable findings are resolved or blocked; report fixes, tests, outcomes, remaining risks, and blockers.
6. If the cycle hit real framework friction or produced reusable lessons, optionally capture an experience entry per `framework-improvement.md`.
