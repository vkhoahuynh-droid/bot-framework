# RTK: optional CLI output efficiency

Use Rust Token Killer (https://github.com/rtk-ai/rtk) for supported, routine build, lint, test and Git inspection commands. It reduces the amount of terminal output the coding agent reads, not the validation scope. It does not replace Clippy, the compiler, tests, or independent solver verification.

## Discover once, not for every command

- Check `rtk --version` and `rtk gain` to distinguish Rust Token Killer from unrelated executables of the same name. Check installed-version help or upstream documentation for supported command forms as needed. Recheck if the executable, configuration or environment changes.
- Use explicit CLI invocation; no MCP registration, global hooks, auto-rewrites or `rtk init` are required. Do not install tools or edit user configuration without authorization. If an existing hook affects native output, use the client's supported bypass or report the limitation.
- If RTK is absent, incompatible, untrusted or lacks the needed filter, execute the original native command. Do not block validation or install dependencies just to save tokens.

## Routine validation

Examples for a Rust workspace, where the installed RTK supports them:

```sh
cargo fmt --all -- --check
rtk cargo check --workspace --all-targets
rtk cargo clippy --workspace --all-targets -- -D warnings
rtk cargo test --workspace --all-targets
```

Other examples, only for configured tools: `rtk pytest`, `rtk go test ./...`, `rtk git status`. Discover other supported forms from installed-version help. Preserve all original arguments, feature/target coverage, working directory, relevant environment, test selection and exit status. Do not use a shell pipeline that masks failure. Record the actual command and result; never infer a pass merely from a short or empty summary. Verify exit-code forwarding with a harmless controlled failure for an unfamiliar version when necessary; use native execution if uncertain. Do not use RTK to conceal compiler diagnostics or make a failing check appear successful.

## Full diagnostics and reliable evidence

- Keep filtered output for routine feedback only. When failures, omissions or ambiguity occur, recover full diagnostics from the exact run using the RTK-provided hint, e.g. `rtk recall HASH` (replace HASH with the emitted value), or the provided raw log path. Recovery depends on version, command and settings; do not assume a log exists. Inspect relevant portions rather than dumping everything into context.
- Where exact full logs are required, or recovery is not reliable, run the native command from the start and store output locally in an authorized private, ignored location. Example for a POSIX shell in the project root (choose a new filename each run):

```sh
mkdir -p artifacts/validation
# Choose a new, unused log path; avoid overwriting existing evidence.
log=$(mktemp artifacts/validation/clippy.XXXXXX) || exit 1
cargo clippy --workspace --all-targets -- -D warnings > "$log" 2>&1
status=$?
printf 'Clippy exit=%s log=%s\n' "$status" "$log"
exit "$status"
```

  Run this as a separate shell command, not as a sourced script. On other shells use equivalent redirection and capture the native process exit code immediately. Read targeted log sections. Do not rerun side-effectful or expensive tests blindly to recover output; if full logs are essential, capture them up front. If a safe rerun is needed, label it separately, not as the original run. Missing evidence must be disclosed.
- Use native or structured output for exact solver solutions, puzzle mechanics, test assertions, crash traces, security-sensitive investigation, coverage, machine-readable reports, and benchmarks where filtering could lose information. Keep REA evidence and cache fingerprints unfiltered; use bounded native searches and local artifacts instead.
- Do not send secrets, private game data, credentials or sensitive logs through RTK or store them in context. RTK may retain command/output history locally. Review its retention, privacy and telemetry settings for your installed version before use; avoid committing logs, and use native tools for sensitive tasks. Do not modify global settings without authorization.

## Completion

Run all checks required by `validation.md`, including mandatory Clippy for Rust, regardless of RTK availability. Use focused checks during editing and fresh comprehensive applicable checks before completion. Report failures, blockers, command exit results, native fallback, and any missing diagnostics. If useful, consult `rtk gain` for estimated output savings; do not report these as measured total model token or billing savings. Keep RTK out of deployed bot dependencies and do not add a separate agent for it.
