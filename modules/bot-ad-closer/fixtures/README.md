# Ad-closer fixtures

Every ad frame a bot could not close, and every game frame a detector wrongly fired on,
becomes a regression fixture here. `tests/fixture_suite.rs` runs the default
`DetectorPipeline` over every row of `manifest.tsv` on each `cargo test`.

## Format

- Frames are **binary PPM (`P6`, 8-bit, maxval 255)** so the harness stays dependency-free.
- `manifest.tsv` is tab-separated: `file case kind x y tol note` (see its header).
  - `positive`: the first (tapped) candidate and a candidate of `kind` must both lie within
    `tol` px of `(x, y)`.
  - `negative`: the pipeline must return no candidates.

## Adding a captured frame

1. Take the frame the bot recorded with `record_unknown` (e.g. `artifacts/unknown/*.png`;
   the detail line carries `activity`, `res`, `candidates`, …). Strip anything personal.
2. Convert to PPM at the **original resolution** (do not resize; detectors scale by width):
   - ImageMagick: `magick frame.png -depth 8 fixtures/captured/<game>-<network>-<n>.ppm`
   - Python/Pillow: `Image.open("frame.png").convert("RGB").save("x.ppm")`
3. Find the true control centre in an image viewer and add a manifest row, e.g.
   `captured/fillwords-applovin-01.ppm	positive	skip_glyph	1012	88	8	Fillwords AppLovin end card 2026-12`
   (use `negative` with `-` columns for a frame that must produce no tap).
4. Run `cargo test --test fixture_suite`. A new positive that fails is the bug report:
   fix or add a detector (see `../README.md`) until it passes **and** every existing
   negative still passes. Never loosen a threshold without a negative fixture proving it
   stays off game screens.

Large captures (~2–6 MB each at phone resolution) are fine but keep the set curated: one
frame per distinct ad layout, plus negatives for any game screen that ever caused a
false tap.

## Synthetic fixtures

`synthetic/*.ppm` are generated from `bot_ad_closer::image::fixtures` drawing helpers and
prove the harness end to end. Regenerate with
`cargo test --test fixture_suite -- --ignored regenerate_synthetic_fixtures`;
`checked_in_synthetic_fixtures_match_their_generator` fails if they go stale.
