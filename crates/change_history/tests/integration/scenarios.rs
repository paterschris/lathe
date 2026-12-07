//! Runs the change history scenarios through the Rust port and compares them with the
//! output of Scintilla's own ChangeHistory, recorded once by the C++ harness.

use crate::common;
use std::fs;
use std::path::{Path, PathBuf};

fn scripts_in(directory: &Path) -> Vec<PathBuf> {
    let mut scripts: Vec<PathBuf> = fs::read_dir(directory)
        .expect("scenario directory should exist")
        .map(|entry| entry.expect("readable directory entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "script")
        })
        .collect();

    scripts.sort();

    scripts
}

#[test]
fn scenarios_match_scintilla() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scenarios");
    let scripts = scripts_in(&directory);

    assert_eq!(scripts.len(), 13, "expected 13 scenario scripts");

    for script_path in scripts {
        let expected_path = script_path.with_extension("expected");
        let script = fs::read_to_string(&script_path).expect("scenario script should be readable");
        let expected =
            fs::read_to_string(&expected_path).expect("scenario expectation should be readable");
        let actual = common::run_script(&script);

        assert_eq!(
            actual,
            expected,
            "{} diverged from Scintilla: {}",
            script_path.display(),
            common::first_difference(&expected, &actual)
        );
    }
}
