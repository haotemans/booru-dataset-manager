//! Opt-in timing of the actual desktop paths. No live catalog or network.
use crate::{
    app::BdmApp,
    model::{Media, Preferences},
};
use std::time::{Duration, Instant};

/// Nearest-rank percentiles; retain chronological samples for comparison.
pub(crate) fn summary(samples: &[Duration]) -> serde_json::Value {
    assert!(!samples.is_empty());
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = |p: usize| sorted[(p * sorted.len()).div_ceil(100) - 1].as_nanos();
    serde_json::json!({
        "n": sorted.len(),
        "mean_ns": sorted.iter().map(|s| s.as_nanos()).sum::<u128>() / sorted.len() as u128,
        "p50_ns": rank(50), "p95_ns": rank(95), "peak_ns": rank(100)
    })
}

const SEED: usize = 17;
const SIZES: [usize; 6] = [1_000, 10_000, 50_000, 100_000, 500_000, 1_000_000];
const CASES: [(&str, &str, usize, usize); 5] = [
    // Name, query, review filter, exact fraction's denominator.
    ("all", "", 0, 1),
    ("common", "风景", 0, 2),
    ("rare", "rare_000", 0, 1_000),
    ("combined", "风景 SUN", 1, 20),
    ("absent", "不存在", 0, 0),
];

fn fixture(rows: usize) -> BdmApp {
    assert!(SIZES.contains(&rows));
    let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
    app.library.media = (1..=rows)
        .map(|id| {
            // 37 and 1000 are coprime: each block contains all 1000 buckets once.
            let bucket = (id * 37 + SEED) % 1_000;
            Media {
                id,
                artist: None,
                character: None,
                tags: vec![
                    if bucket.is_multiple_of(2) {
                        "风景"
                    } else {
                        "人物"
                    }
                    .into(),
                    if bucket.is_multiple_of(4) {
                        "sun"
                    } else {
                        "rain"
                    }
                    .into(),
                    format!("rare_{bucket:03}"),
                ],
                keep: bucket.is_multiple_of(5),
                optimized: false,
                caption: false,
                width: 1024,
                height: 1024,
                rating: 0,
            }
        })
        .collect();
    app
}

fn measure(app: &mut BdmApp, case: usize) -> Duration {
    let (name, query, review, denominator) = CASES[case];
    app.query = query.into();
    app.review_filter = review;
    let start = Instant::now();
    let result = app.filtered_media();
    let elapsed = start.elapsed();
    let expected = app
        .library
        .media
        .len()
        .checked_div(denominator)
        .unwrap_or(0);
    assert_eq!(result.len(), expected, "{name}");
    assert!(result.windows(2).all(|pair| pair[0].id > pair[1].id));
    assert!(result.iter().all(|row| {
        assert!((1..=app.library.media.len()).contains(&row.id));
        let bucket = (row.id * 37 + SEED) % 1_000;
        match name {
            "all" => true,
            "common" => bucket.is_multiple_of(2),
            "rare" => bucket == 0,
            "combined" => bucket.is_multiple_of(20),
            _ => false,
        }
    }));
    elapsed
}

#[test]
fn check_fixture_counts_order_and_nearest_rank() {
    let mut app = fixture(1_000);
    for case in 0..CASES.len() {
        measure(&mut app, case);
    }
    let times = (1..=20).rev().map(Duration::from_nanos).collect::<Vec<_>>();
    assert_eq!(
        summary(&times),
        serde_json::json!({
            "n":20, "mean_ns":10, "p50_ns":10, "p95_ns":19, "peak_ns":20
        })
    );
}

#[test]
#[ignore = "opt-in desktop filter benchmark; synthetic metadata only"]
fn desktop_filter_latency() {
    let rows = match std::env::var("BDM_BENCH_ROWS") {
        Ok(value) => value.parse::<usize>().expect("numeric BDM_BENCH_ROWS"),
        Err(std::env::VarError::NotPresent) => SIZES[0],
        Err(err) => panic!("invalid BDM_BENCH_ROWS: {err}"),
    };
    let mut app = fixture(rows);
    let mut samples = vec![Vec::new(); CASES.len()];
    // One first pass per case; rotate starting case to balance ordering effects.
    for round in 0..=20 {
        for offset in 0..CASES.len() {
            let case = (round + offset) % CASES.len();
            samples[case].push(measure(&mut app, case));
        }
    }
    for (case, times) in samples.iter().enumerate() {
        let warm = &times[1..];
        eprintln!(
            "BDM_BENCH {}",
            serde_json::json!({
                "path":"BdmApp.filtered_media", "rows":rows, "seed":SEED, "case":CASES[case].0,
                "first_ns":times[0].as_nanos(), "warm":summary(warm),
                "raw_ns":warm.iter().map(|t| t.as_nanos()).collect::<Vec<_>>()
            })
        );
    }
}
