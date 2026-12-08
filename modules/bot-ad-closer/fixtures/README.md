# Ad-closer fixtures

Every ad frame a bot could not close, and every game frame a detector wrongly fired on,
becomes a regression fixture here. `tests/fixture_suite.rs` runs the default
`DetectorPipeline` over both the in-memory synthetic cases and every captured row of
`manifest.tsv` on each `cargo test`.

## Format

- Real captured frames are **compact PNGs** at original capture resolution, decoded in tests
  via the `png` `[dev-dependencies]` crate (the library itself remains 100% pure `std`).
- `manifest.tsv` is tab-separated: `file case kind x y tol note` (see its header).
  - `positive`: the first (tapped) candidate and a candidate of `kind` must both lie within
    `tol` px of `(x, y)`.
  - `negative`: the pipeline must return no candidates.

## Adding a captured frame

1. Take the frame the bot recorded with `record_unknown` (e.g. `artifacts/unknown/*.png`;
   the detail line carries `activity`, `res`, `candidates`, …). Strip anything personal.
2. Save it as a PNG at the **original resolution** (do not resize; detectors scale by width)
   under `fixtures/captured/<game>-<network>-<n>.png`.
3. Find the true control centre in an image viewer and add a manifest row, e.g.
   `captured/fillwords-applovin-01.png	positive	skip_glyph	1012	88	8	Fillwords AppLovin end card 2026-12`
   (use `negative` with `-` columns for a frame that must produce no tap).
4. Run `cargo test --test fixture_suite`. A new positive that fails is the bug report:
   fix or add a detector (see `../README.md`) until it passes **and** every existing
   negative still passes. Never loosen a threshold without a negative fixture proving it
   stays off game screens.

Keep the captured set curated: one PNG per distinct ad layout, plus negatives for any game
screen that ever caused a false tap.

## Synthetic fixtures

Synthetic positive and negative cases are generated deterministically **in memory** inside
`tests/fixture_suite.rs` using `bot_ad_closer::image::fixtures` drawing helpers — no
synthetic image files are checked into git.
