//! Fixture regression harness: every row of `fixtures/manifest.tsv` is loaded (binary
//! PPM `P6`, zero-dependency decoder below) and checked against the default pipeline.
//!
//! * `positive`: the first (tapped) candidate lies within `tol` px of `(x, y)` and some
//!   candidate of the expected `kind` lies within `tol` px of `(x, y)`.
//! * `negative`: the pipeline returns no candidate at all.
//!
//! Regenerate the synthetic fixtures with
//! `cargo test --test fixture_suite -- --ignored regenerate_synthetic_fixtures`.

use bot_ad_closer::image::fixtures::{draw_disc, draw_skip, draw_x, noisy, WHITE};
use bot_ad_closer::{DetectorPipeline, RgbImage};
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

/// Reads one whitespace-delimited header token, skipping `#` comments.
fn header_token(bytes: &[u8], pos: &mut usize) -> Result<String, String> {
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        break;
    }
    let start = *pos;
    while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    if start == *pos {
        return Err("truncated PPM header".to_string());
    }
    Ok(String::from_utf8_lossy(&bytes[start..*pos]).into_owned())
}

fn decode_ppm(bytes: &[u8]) -> Result<RgbImage, String> {
    let mut pos = 0;
    let magic = header_token(bytes, &mut pos)?;
    if magic != "P6" {
        return Err(format!("not a binary PPM (P6): magic {magic:?}"));
    }
    let mut dim = |name: &str| -> Result<u32, String> {
        let t = header_token(bytes, &mut pos)?;
        t.parse::<u32>()
            .map_err(|e| format!("bad {name} {t:?}: {e}"))
    };
    let (w, h, maxval) = (dim("width")?, dim("height")?, dim("maxval")?);
    if maxval != 255 {
        return Err(format!(
            "only 8-bit PPM supported (maxval 255), got {maxval}"
        ));
    }
    pos += 1; // single whitespace byte after maxval
    let need = (w as usize) * (h as usize) * 3;
    let data = bytes
        .get(pos..pos + need)
        .ok_or_else(|| format!("PPM pixel data truncated: need {need} bytes"))?;
    Ok(RgbImage {
        width: w,
        height: h,
        data: data.to_vec(),
    })
}

fn encode_ppm(img: &RgbImage) -> Vec<u8> {
    let mut out = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
    out.extend_from_slice(&img.data);
    out
}

#[test]
fn every_manifest_fixture_matches_its_expectation() {
    let dir = fixtures_dir();
    let manifest = std::fs::read_to_string(dir.join("manifest.tsv"))
        .unwrap_or_else(|e| panic!("read fixtures/manifest.tsv: {e}"));
    let cases = parse_manifest(&manifest).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        cases
            .iter()
            .any(|c| matches!(c.expect, Expect::Positive { .. }))
            && cases.iter().any(|c| matches!(c.expect, Expect::Negative)),
        "manifest needs at least one positive and one negative case"
    );
    let pipeline = DetectorPipeline::default_pipeline();
    let mut failures = Vec::new();
    for case in &cases {
        let path = dir.join(&case.file);
        let img = match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| decode_ppm(&b))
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
        let found = pipeline.scan(&img);
        match &case.expect {
            Expect::Positive { kind, x, y, tol } => {
                let within = |c: &bot_ad_closer::Candidate| {
                    (c.x - x).abs() <= *tol && (c.y - y).abs() <= *tol
                };
                let first_ok = found.first().is_some_and(within);
                let kind_ok = found.iter().any(|c| c.kind.as_str() == kind && within(c));
                if !(first_ok && kind_ok) {
                    failures.push(format!(
                        "line {} {}: expected {kind} at ({x}, {y}) ±{tol}, got {found:?}",
                        case.line, case.file
                    ));
                }
            }
            Expect::Negative => {
                if !found.is_empty() {
                    failures.push(format!(
                        "line {} {}: expected no detections, got {found:?}",
                        case.line, case.file
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "fixture failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn ppm_round_trips_and_rejects_bad_input() {
    let mut img = RgbImage::new(3, 2, (1, 2, 3));
    img.set_pixel(2, 1, (250, 128, 7));
    let decoded = decode_ppm(&encode_ppm(&img));
    assert_eq!(decoded.as_ref(), Ok(&img));
    let with_comment = b"P6\n# captured on device\n1 1\n255\n\x01\x02\x03";
    assert_eq!(decode_ppm(with_comment).map(|i| i.data), Ok(vec![1, 2, 3]));
    assert!(decode_ppm(b"P3\n1 1\n255\n1 2 3").is_err());
    assert!(decode_ppm(b"P6\n2 2\n255\n\x00").is_err());
    assert!(decode_ppm(b"P6\n1 1\n65535\n\x00\x00\x00\x00\x00\x00").is_err());
}

#[test]
fn manifest_parser_reports_bad_rows() {
    assert!(parse_manifest("# only comments\n\n").is_ok_and(|c| c.is_empty()));
    assert!(parse_manifest("a.ppm\tpositive\tclose_x\t1\t2\n").is_err());
    assert!(parse_manifest("a.ppm\tmaybe\t-\t-\t-\t-\n").is_err());
    assert!(parse_manifest("a.ppm\tpositive\tclose_x\tx\t2\t3\n").is_err());
}

/// Synthetic fixtures checked into `fixtures/synthetic/` (deterministic).
fn synthetic_fixtures() -> Vec<(&'static str, RgbImage)> {
    let mut close_x = RgbImage::new(270, 480, WHITE);
    draw_x(&mut close_x, 250, 25, 5);

    let mut skip = RgbImage::new(270, 480, (10, 10, 10));
    draw_skip(&mut skip, 252, 20, 8, (230, 230, 230));

    let mut disc = RgbImage::new(270, 480, WHITE);
    draw_disc(&mut disc, 30, 30, 8);

    vec![
        ("synthetic/close_x_top_right.ppm", close_x),
        ("synthetic/skip_glyph_dark.ppm", skip),
        ("synthetic/corner_disc_top_left.ppm", disc),
        (
            "synthetic/negative_plain_white.ppm",
            RgbImage::new(270, 480, WHITE),
        ),
        ("synthetic/negative_game_texture.ppm", noisy(270, 480, 3)),
    ]
}

#[test]
#[ignore = "writes fixtures/synthetic/*.ppm; run explicitly to regenerate"]
fn regenerate_synthetic_fixtures() {
    let dir = fixtures_dir();
    for (name, img) in synthetic_fixtures() {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("mkdir {parent:?}: {e}"));
        }
        std::fs::write(&path, encode_ppm(&img)).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        let found = DetectorPipeline::default_pipeline().scan(&img);
        println!("{name}: {found:?}");
    }
}

#[test]
fn checked_in_synthetic_fixtures_match_their_generator() {
    for (name, img) in synthetic_fixtures() {
        let path = fixtures_dir().join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
        assert_eq!(decode_ppm(&bytes).as_ref(), Ok(&img), "{name} is stale");
    }
}
