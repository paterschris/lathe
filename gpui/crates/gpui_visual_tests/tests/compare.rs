//! Tests of `compare_render_sets` on small render sets written for each test.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use gpui_visual_tests::{
    ImageEntry, Manifest, Platform,
    compare::{Finding, Report, Shares, Thresholds, compare_render_sets},
};
use image::{Rgba, RgbaImage};

const SIDE: u32 = 100;
const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);
const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);

/// A white image with the first `black_pixels` pixels, in row order, black.
fn image(black_pixels: u32) -> RgbaImage {
    RgbaImage::from_fn(SIDE, SIDE, |x, y| {
        if y * SIDE + x < black_pixels {
            BLACK
        } else {
            WHITE
        }
    })
}

/// A fresh directory for one test.
fn directory(test: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("visual_compare")
        .join(test);
    fs::remove_dir_all(&directory).ok();
    fs::create_dir_all(&directory).unwrap();
    directory
}

/// Writes a render set from `os` holding `images` into `directory/os`.
fn write_set(directory: &Path, os: &str, images: &[(&str, RgbaImage)]) {
    let directory = directory.join(os);
    fs::create_dir_all(&directory).unwrap();
    for (file, image) in images {
        image.save(directory.join(file)).unwrap();
    }
    Manifest {
        platform: Platform {
            os: os.into(),
            arch: "x86_64".into(),
            renderer: "test".into(),
            text_system: "test".into(),
        },
        commit: None,
        runner: None,
        scenes: Vec::new(),
        images: images
            .iter()
            .map(|(file, image)| ImageEntry {
                file: file.to_string(),
                scene: "scene".into(),
                frame: "default".into(),
                scale: 1.,
                backdrop: "light".into(),
                width: image.width(),
                height: image.height(),
            })
            .collect(),
    }
    .write(&directory)
    .unwrap();
}

fn compare(directory: &Path) -> Result<Report> {
    compare_render_sets(
        &directory.join("baseline"),
        &directory.join("current"),
        &directory.join("out"),
        Thresholds::default(),
    )
}

#[test]
fn identical_render_sets_pass() -> Result<()> {
    let directory = directory("identical");
    for set in ["baseline", "current"] {
        write_set(&directory.join(set), "linux", &[("a.png", image(10))]);
        write_set(&directory.join(set), "windows", &[("a.png", image(30))]);
    }
    let report = compare(&directory)?;
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert!(!report.failed());
    Ok(())
}

#[test]
fn a_changed_image_fails_and_saves_its_images() -> Result<()> {
    let directory = directory("changed");
    write_set(
        &directory.join("baseline"),
        "linux",
        &[("a.png", image(10))],
    );
    write_set(&directory.join("current"), "linux", &[("a.png", image(12))]);
    let report = compare(&directory)?;
    assert!(report.failed());
    let [
        Finding::ImageChanged {
            differing_pixels,
            images,
            ..
        },
    ] = report.findings.as_slice()
    else {
        panic!("expected one changed image, got {:?}", report.findings);
    };
    assert_eq!(*differing_pixels, 2);
    for image in images {
        assert!(directory.join("out").join(image).is_file(), "{image:?}");
    }
    Ok(())
}

#[test]
fn a_missing_platform_fails() -> Result<()> {
    let directory = directory("missing_platform");
    write_set(&directory.join("baseline"), "linux", &[("a.png", image(0))]);
    write_set(&directory.join("baseline"), "macos", &[("a.png", image(0))]);
    write_set(&directory.join("current"), "linux", &[("a.png", image(0))]);
    let report = compare(&directory)?;
    assert!(report.failed());
    assert!(matches!(
        report.findings.as_slice(),
        [Finding::PlatformMissing { .. }]
    ));
    Ok(())
}

#[test]
fn added_and_removed_images_only_inform() -> Result<()> {
    let directory = directory("added_removed");
    write_set(
        &directory.join("baseline"),
        "linux",
        &[("old.png", image(0))],
    );
    write_set(
        &directory.join("current"),
        "linux",
        &[("new.png", image(0))],
    );
    let report = compare(&directory)?;
    assert!(!report.failed(), "{:?}", report.findings);
    assert_eq!(report.findings.len(), 2);
    Ok(())
}

#[test]
fn without_a_baseline_every_platform_is_new() -> Result<()> {
    let directory = directory("no_baseline");
    write_set(&directory.join("current"), "linux", &[("a.png", image(0))]);
    write_set(&directory.join("current"), "macos", &[("a.png", image(5))]);
    let report = compare(&directory)?;
    assert!(!report.failed());
    assert!(
        report
            .findings
            .iter()
            .all(|finding| matches!(finding, Finding::PlatformAdded { .. }))
    );
    Ok(())
}

#[test]
fn platforms_that_grow_apart_fail_and_ones_that_grow_together_inform() -> Result<()> {
    // 10,000 pixels, so the default margin of 0.1% is 10 pixels.
    let directory = directory("cross_platform");
    write_set(
        &directory.join("baseline"),
        "linux",
        &[("apart.png", image(0)), ("together.png", image(0))],
    );
    write_set(
        &directory.join("baseline"),
        "macos",
        &[("apart.png", image(100)), ("together.png", image(100))],
    );
    write_set(
        &directory.join("current"),
        "linux",
        &[("apart.png", image(0)), ("together.png", image(0))],
    );
    write_set(
        &directory.join("current"),
        "macos",
        &[("apart.png", image(200)), ("together.png", image(50))],
    );
    let report = compare(&directory)?;

    let diverged: Vec<&str> = report
        .findings
        .iter()
        .filter_map(|finding| match finding {
            Finding::PlatformsDiverged { file, .. } => Some(file.as_str()),
            _ => None,
        })
        .collect();
    let converged: Vec<&str> = report
        .findings
        .iter()
        .filter_map(|finding| match finding {
            Finding::PlatformsConverged { file, .. } => Some(file.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(diverged, ["apart.png"]);
    assert_eq!(converged, ["together.png"]);
    Ok(())
}

#[test]
fn cross_platform_differences_within_the_margin_pass() -> Result<()> {
    let directory = directory("cross_platform_margin");
    write_set(&directory.join("baseline"), "linux", &[("a.png", image(0))]);
    write_set(
        &directory.join("baseline"),
        "macos",
        &[("a.png", image(100))],
    );
    write_set(&directory.join("current"), "linux", &[("a.png", image(0))]);
    write_set(
        &directory.join("current"),
        "macos",
        &[("a.png", image(105))],
    );
    let report = compare(&directory)?;
    assert!(
        !report
            .findings
            .iter()
            .any(|finding| matches!(finding, Finding::PlatformsDiverged { .. })),
        "{:?}",
        report.findings
    );
    Ok(())
}

#[test]
fn every_image_of_a_platform_pair_records_its_shares() -> Result<()> {
    let directory = directory("platform_pairs");
    write_set(&directory.join("baseline"), "linux", &[("a.png", image(0))]);
    write_set(
        &directory.join("baseline"),
        "macos",
        &[("a.png", image(100))],
    );
    write_set(&directory.join("current"), "linux", &[("a.png", image(0))]);
    write_set(
        &directory.join("current"),
        "macos",
        &[("a.png", image(105))],
    );
    let report = compare(&directory)?;

    let [pair] = report.platform_pairs.as_slice() else {
        panic!("expected one pair: {:?}", report.platform_pairs);
    };
    assert_eq!(
        (pair.platforms.0.to_string(), pair.platforms.1.to_string()),
        ("linux".to_string(), "macos".to_string())
    );
    assert_eq!(
        pair.images.get("a.png"),
        Some(&Shares {
            baseline: 0.01,
            current: 0.0105,
        })
    );
    Ok(())
}

#[test]
fn the_json_report_marks_which_findings_fail() -> Result<()> {
    let directory = directory("json_failures");
    write_set(&directory.join("baseline"), "linux", &[("a.png", image(0))]);
    write_set(
        &directory.join("current"),
        "linux",
        &[("a.png", image(1)), ("b.png", image(0))],
    );
    let report = serde_json::to_value(compare(&directory)?)?;

    let findings: Vec<(&str, bool)> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            (
                finding["kind"].as_str().unwrap(),
                finding["failure"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(findings, [("image_added", false), ("image_changed", true)]);
    Ok(())
}
