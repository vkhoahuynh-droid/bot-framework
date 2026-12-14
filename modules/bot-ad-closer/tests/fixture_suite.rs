//! Fixture regression harness:
//!
//! - Synthetic cases are generated deterministically in memory from
//!   `bot_ad_closer::image::fixtures` drawing helpers (no checked-in `.ppm` files).
//! - Real captured fixtures listed in `fixtures/manifest.tsv` are stored as compact PNGs
//!   and decoded via the `png` `[dev-dependencies]` crate (the library itself remains pure
//!   `std`).
//!
//! Expectation rules (shared by both synthetic and captured fixtures):
//! * `positive`: the first (tapped) candidate lies within `tol` px of `(x, y)` and some
//!   candidate of the expected `kind` lies within `tol` px of `(x, y)`.
//! * `negative`: the pipeline returns no candidate at all.

use bot_ad_closer::image::fixtures::{
    draw_chevron, draw_disc, draw_fast_forward, draw_hollow_skip, draw_ring_x, draw_skip, draw_x,
    noisy, WHITE,
};
use bot_ad_closer::{
    fast_forward_ready, find_close_x, find_fast_forward, find_hollow_skip_glyph, find_skip_glyph,
    DetectorPipeline, RgbImage,
};
use std::io::Cursor;
use std::path::{Path, PathBuf};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

#[derive(Debug)]
enum Expect {
    Positive {
        kind: String,
        x: i32,
        y: i32,
        tol: i32,
    },
    Negative,
}

#[derive(Debug)]
struct Case {
    line: usize,
    file: String,
    expect: Expect,
}

fn parse_manifest(text: &str) -> Result<Vec<Case>, String> {
    let mut cases = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let row = raw.trim_end_matches('\r');
        if row.trim().is_empty() || row.trim_start().starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = row.split('\t').map(str::trim).collect();
        if cols.len() < 6 {
            return Err(format!(
                "manifest line {line}: expected >= 6 tab-separated columns, got {}: {row:?}",
                cols.len()
            ));
        }
        let num = |idx: usize, name: &str| -> Result<i32, String> {
            cols[idx]
                .parse::<i32>()
                .map_err(|e| format!("manifest line {line}: bad {name} {:?}: {e}", cols[idx]))
        };
        let expect = match cols[1] {
            "positive" => Expect::Positive {
                kind: cols[2].to_string(),
                x: num(3, "x")?,
                y: num(4, "y")?,
                tol: num(5, "tol")?,
            },
            "negative" => Expect::Negative,
            other => {
                return Err(format!(
                    "manifest line {line}: case must be positive|negative, got {other:?}"
                ))
            }
        };
        cases.push(Case {
            line,
            file: cols[0].to_string(),
            expect,
        });
    }
    Ok(cases)
}

fn decode_png(bytes: &[u8]) -> Result<RgbImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header error: {e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG decode error: {e}"))?;
    let raw = &buf[..info.buffer_size()];
    let pixels = (info.width as usize) * (info.height as usize);
    let data = match info.color_type {
        png::ColorType::Rgb => raw.to_vec(),
        png::ColorType::Rgba => {
            let mut rgb = Vec::with_capacity(pixels * 3);
            for chunk in raw.chunks_exact(4) {
                rgb.extend_from_slice(&chunk[..3]);
            }
            rgb
        }
        png::ColorType::Grayscale => {
            let mut rgb = Vec::with_capacity(pixels * 3);
            for &g in raw {
                rgb.extend_from_slice(&[g, g, g]);
            }
            rgb
        }
        png::ColorType::GrayscaleAlpha => {
            let mut rgb = Vec::with_capacity(pixels * 3);
            for chunk in raw.chunks_exact(2) {
                let g = chunk[0];
                rgb.extend_from_slice(&[g, g, g]);
            }
            rgb
        }
        other => {
            return Err(format!("unsupported PNG color type: {other:?}"));
        }
    };
    if data.len() != pixels * 3 {
        return Err(format!(
            "unexpected RGB buffer length: got {}, expected {}",
            data.len(),
            pixels * 3
        ));
    }
    Ok(RgbImage {
        width: info.width,
        height: info.height,
        data,
    })
}

fn check_expectation(
    pipeline: &DetectorPipeline,
    label: &str,
    img: &RgbImage,
    expect: &Expect,
) -> Option<String> {
    let found = pipeline.scan(img);
    match expect {
        Expect::Positive { kind, x, y, tol } => {
            let within =
                |c: &bot_ad_closer::Candidate| (c.x - x).abs() <= *tol && (c.y - y).abs() <= *tol;
            let first_ok = found.first().is_some_and(within);
            let kind_ok = found.iter().any(|c| c.kind.as_str() == kind && within(c));
            if !(first_ok && kind_ok) {
                return Some(format!(
                    "{label}: expected {kind} at ({x}, {y}) ±{tol}, got {found:?}"
                ));
            }
        }
        Expect::Negative => {
            if !found.is_empty() {
                return Some(format!("{label}: expected no detections, got {found:?}"));
            }
        }
    }
    None
}

/// Deterministic in-memory synthetic fixtures covering each built-in detector and negatives.
fn synthetic_cases() -> Vec<(&'static str, RgbImage, Expect)> {
    let mut fast_forward = RgbImage::new(270, 480, (25, 25, 25));
    draw_fast_forward(&mut fast_forward, 240, 28, 10, (245, 245, 245));

    let mut close_x = RgbImage::new(270, 480, WHITE);
    draw_x(&mut close_x, 250, 25, 5);

    let mut skip = RgbImage::new(270, 480, (10, 10, 10));
    draw_skip(&mut skip, 252, 20, 8, (230, 230, 230));

    let mut hollow_skip = RgbImage::new(270, 480, (30, 30, 30));
    draw_hollow_skip(&mut hollow_skip, 24, 28, 8, (240, 240, 240));

    let mut disc = RgbImage::new(270, 480, WHITE);
    draw_disc(&mut disc, 30, 30, 8);

    let mut chevron = RgbImage::new(270, 480, WHITE);
    for y in 16..42 {
        for x in 180..260 {
            chevron.set_pixel(x, y, (28, 36, 40));
        }
    }
    draw_chevron(&mut chevron, 244, 29, 10, (240, 240, 240));

    let mut ring_x = RgbImage::new(270, 480, (40, 44, 52));
    draw_ring_x(&mut ring_x, 250, 30, 8, (235, 235, 235));

    vec![
        (
            "synthetic/fast_forward_top_right",
            fast_forward,
            Expect::Positive {
                kind: "fast_forward".to_string(),
                x: 240,
                y: 28,
                tol: 3,
            },
        ),
        (
            "synthetic/close_x_top_right",
            close_x,
            Expect::Positive {
                kind: "close_x".to_string(),
                x: 250,
                y: 25,
                tol: 3,
            },
        ),
        (
            "synthetic/skip_glyph_dark",
            skip,
            Expect::Positive {
                kind: "skip_glyph".to_string(),
                x: 252,
                y: 20,
                tol: 3,
            },
        ),
        (
            "synthetic/hollow_skip_glyph_top_left",
            hollow_skip,
            Expect::Positive {
                kind: "hollow_skip_glyph".to_string(),
                x: 24,
                y: 28,
                tol: 3,
            },
        ),
        (
            "synthetic/corner_disc_top_left",
            disc,
            Expect::Positive {
                kind: "corner_disc".to_string(),
                x: 30,
                y: 30,
                tol: 3,
            },
        ),
        (
            "synthetic/corner_chevron_top_right",
            chevron,
            Expect::Positive {
                kind: "corner_chevron".to_string(),
                x: 244,
                y: 29,
                tol: 4,
            },
        ),
        (
            "synthetic/ring_close_x_top_right",
            ring_x,
            Expect::Positive {
                kind: "ring_close_x".to_string(),
                x: 250,
                y: 30,
                tol: 4,
            },
        ),
        (
            "synthetic/negative_plain_white",
            RgbImage::new(270, 480, WHITE),
            Expect::Negative,
        ),
        (
            "synthetic/negative_game_texture",
            noisy(270, 480, 3),
            Expect::Negative,
        ),
    ]
}

#[test]
fn synthetic_fixtures_match_their_expectations() {
    let cases = synthetic_cases();
    assert!(
        cases
            .iter()
            .any(|(_, _, expect)| matches!(expect, Expect::Positive { .. }))
            && cases
                .iter()
                .any(|(_, _, expect)| matches!(expect, Expect::Negative)),
        "synthetic suite needs at least one positive and one negative case"
    );
    let pipeline = DetectorPipeline::default_pipeline();
    let mut failures = Vec::new();
    for (name, img, expect) in &cases {
        if let Some(err) = check_expectation(&pipeline, name, img, expect) {
            failures.push(err);
        }
    }
    assert!(
        failures.is_empty(),
        "synthetic fixture failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_manifest_fixture_matches_its_expectation() {
    let dir = fixtures_dir();
    let manifest = std::fs::read_to_string(dir.join("manifest.tsv"))
        .unwrap_or_else(|e| panic!("read fixtures/manifest.tsv: {e}"));
    let cases = parse_manifest(&manifest).unwrap_or_else(|e| panic!("{e}"));
    let pipeline = DetectorPipeline::default_pipeline();
    let mut failures = Vec::new();
    for case in &cases {
        let path = dir.join(&case.file);
        let img = match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| decode_png(&b))
        {
            Ok(img) => img,
            Err(e) => {
                failures.push(format!(
                    "line {} {}: load failed: {e}",
                    case.line, case.file
                ));
                continue;
            }
        };
        let label = format!("line {} {}", case.line, case.file);
        if let Some(err) = check_expectation(&pipeline, &label, &img, &case.expect) {
            failures.push(err);
        }
    }
    assert!(
        failures.is_empty(),
        "fixture failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn png_round_trips_and_rejects_bad_input() {
    let mut img = RgbImage::new(3, 2, (1, 2, 3));
    img.set_pixel(2, 1, (250, 128, 7));

    let mut rgb_png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut rgb_png, img.width, img.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("write RGB PNG header");
        writer
            .write_image_data(&img.data)
            .expect("write RGB PNG data");
    }
    assert_eq!(decode_png(&rgb_png).as_ref(), Ok(&img));

    // RGBA captures (e.g. Android screencap -p) drop alpha cleanly into RgbImage.
    let mut rgba_png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut rgba_png, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("write RGBA PNG header");
        writer
            .write_image_data(&[10, 20, 30, 255, 40, 50, 60, 128])
            .expect("write RGBA PNG data");
    }
    assert_eq!(
        decode_png(&rgba_png).map(|i| (i.width, i.height, i.data)),
        Ok((2, 1, vec![10, 20, 30, 40, 50, 60]))
    );

    assert!(decode_png(b"not a png").is_err());
    assert!(decode_png(&rgb_png[..12]).is_err());
}

#[test]
fn fyber_skip_pill_readiness_and_admob_hollow_skip_isolation() {
    let dir = fixtures_dir().join("captured");
    let load = |name: &str| {
        let bytes = std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"));
        decode_png(&bytes).unwrap_or_else(|e| panic!("decode {name}: {e}"))
    };

    for (name, expected_ready) in [
        ("ad_fyber_skip_pill_counting.png", false),
        ("ad_fyber_skip_pill_ready.png", true),
    ] {
        let img = load(name);
        let (x, y, score) = find_fast_forward(&img).unwrap_or_else(|| panic!("pill on {name}"));
        assert!(
            (x - 966).abs() <= 12 && (y - 182).abs() <= 12,
            "{name}: ({x}, {y}) score={score}"
        );
        assert_eq!(
            fast_forward_ready(&img, x, y),
            expected_ready,
            "{name} readiness"
        );
        assert_eq!(find_hollow_skip_glyph(&img), None, "{name}");
    }

    let admob = load("ad_admob_hollow_skip.png");
    let (x, y, score) = find_hollow_skip_glyph(&admob).expect("hollow skip on AdMob");
    assert!((x - 58).abs() <= 10 && (y - 170).abs() <= 10, "({x}, {y})");
    assert!(score >= 0.72, "score={score}");
    assert_eq!(find_fast_forward(&admob), None);
    assert_eq!(find_close_x(&admob), None);
    assert_eq!(find_skip_glyph(&admob), None);

    let endcard = load("ad_fyber_endcard_x.png");
    let (x, y, _) = find_close_x(&endcard).expect("close X on Fyber endcard");
    assert!(
        (x - 1034).abs() <= 15 && (y - 156).abs() <= 15,
        "({x}, {y})"
    );
    assert_eq!(find_fast_forward(&endcard), None);
    assert_eq!(find_hollow_skip_glyph(&endcard), None);

    for neg in [
        "meta_open_website_pill.png",
        "meta_redfin_skip_disc.png",
        "meta_pemco_no_control.png",
    ] {
        let img = load(neg);
        assert_eq!(find_fast_forward(&img), None, "fast_forward on {neg}");
        assert_eq!(
            find_hollow_skip_glyph(&img),
            None,
            "hollow_skip_glyph on {neg}"
        );
    }
}

#[test]
fn manifest_parser_reports_bad_rows() {
    assert!(parse_manifest("# only comments\n\n").is_ok_and(|c| c.is_empty()));
    assert!(parse_manifest("a.png\tpositive\tclose_x\t1\t2\n").is_err());
    assert!(parse_manifest("a.png\tmaybe\t-\t-\t-\t-\n").is_err());
    assert!(parse_manifest("a.png\tpositive\tclose_x\tx\t2\t3\n").is_err());
}
