# Framework improvement & experience capture

Load at the end of a substantive session (to capture lessons) or before changing the framework itself (`protocols/`, `templates/`, `tools/bot-kit/`). The ledger lives only in the Bot Framework checkout: `experience/index.json` is the source of truth, and `experience/HISTORY.md` and `experience/ARCHIVE.md` are rendered from it by `tools/bot-kit/experience.py` (Python 3.9+, stdlib only). Never edit the rendered files by hand. Installed bot repos have the tool but no `experience/` directory; point it at the framework with `--framework-root <path-to-bot-framework>`.

## End-of-session capture
- **Only after substantive sessions:** a new bot, a completed migration, or a full maintenance cycle that hit real framework friction or produced a reusable lesson. Skip trivial one-line bot tweaks.
- **Never in Audit mode.** Audit-only means no writes (`ENGINEERING.md`); report lessons in the conversation instead.
- **Isolated bot repo** (no access to the framework): write `artifacts/experience-entry.md` in the format below and summarize it in the final handoff. It can be imported later:
  `python tools/bot-kit/experience.py import artifacts/experience-entry.md --framework-root <path-to-bot-framework>`
- **Framework accessible:** read `experience/HISTORY.md` first. If an open item matches, `bump` it with this session instead of adding a duplicate. Then record the session with `init-entry` (fill in the created file) or `import`.
- Keep entries short. Record evidence (command, file, symptom), not narrative. Never store secrets, tokens, device serials or private paths.

## Entry format
`import` reads the metadata bullets before the first `##` heading and turns each bullet in the friction and proposal sections into an item. Write `- [area-tag] text (target: path)`; untagged bullets get the tag `general`. Within one entry a proposal with the same tag as a friction bullet joins that item (its target and text are kept). An exact match (same tag and summary) with an open item bumps it.

```markdown
# Experience entry: <slug>

- Date: YYYY-MM-DD
- Bot/game: <name>
- Stack/platform: <stack>
- Mode: <mode>
- Kit version/commit: <commit>
- Summary: <one line>

## What worked well
- <what to keep doing>

## Friction, gaps & failures
- [area-tag] <what went wrong or was missing> (target: <protocols/... | templates/... | tools/bot-kit/...>)

## Workarounds used
- <workaround and why it was needed>

## Proposed framework improvements
- [area-tag] <change to make> (target: <path>) (status: proposed)
```

Tags name an area (`adb`, `ocr`, `solver`, `installer`, `protocol-modes`, ...). Reuse the tag of a matching open item.

## Improving the framework: look at history first
1. Read `experience/HISTORY.md` before proposing or implementing framework changes. For high-count or open items, read the linked `experience/entries/*.md`.
2. Prioritize recurring friction (`count > 1`) and evidenced gaps over speculative changes. One-off items need clear evidence before they justify a change.
3. Deduplicate: `experience.py prune --dry-run` lists merge candidates (open items sharing a tag or target). Merge true duplicates with `experience.py merge <keep-id> <drop-id...>`.
4. Implement the smallest complete fix in `protocols/`, `templates/` or `tools/bot-kit/` and validate it (`protocols/validation.md`).
5. Graduate, then prune: `experience.py resolve <id> --status applied --note "<what changed>"` (or `--status wontfix --note "<why>"`), then `experience.py prune` to move resolved items into `experience/ARCHIVE.md`. Add `--delete-resolved-entries` to delete entry files whose items are all resolved (git history keeps them).

## Command reference
| Command | Effect |
| --- | --- |
| `init-entry --slug S --bot B --stack T --mode M [--date D] [--summary X]` | Create `experience/entries/<date>-<slug>.md` from `experience/TEMPLATE.md` and register the session |
| `import FILE [--slug S] [--date D] [--merge-into ID] [--tag T --summary X [--target P]]` | Copy an entry into `experience/entries/`, register the session and record its items (`--merge-into` folds them all into one open item) |
| `add-item --tag T --summary X [--target P] [--session S] [--note N]` | Add an open item `EXP-NNN` |
| `bump ID [--session S] [--note N] [--date D]` | Count another occurrence of an open item |
| `merge KEEP DROP... [--summary X] [--target P]` | Fold open duplicates into `KEEP` |
| `resolve ID --status applied\|wontfix [--note N] [--date D]` | Mark resolved (stays in `HISTORY.md` until pruned) |
| `prune [--dry-run] [--delete-resolved-entries]` | Archive resolved items; print JSON with archived IDs, merge candidates and deleted entries |
| `list [--status open\|applied\|wontfix\|archived\|all] [--tag T] [--json]` | List items |
| `render` | Re-render `HISTORY.md` and `ARCHIVE.md` from `index.json` |

Item fields (schema 1): `id`, `tag`, `count`, `summary`, `proposed_target`, `status` (`open`, `applied`, `wontfix`), `first_seen`, `last_seen`, `seen_in` (session slugs), `notes`, `resolution_note`, `resolved_on`. Sessions: `date`, `slug`, `bot`, `stack`, `mode`, `status` (`recorded`, `imported`, `pruned`), `summary`, `entry_path`, `item_ids`.
