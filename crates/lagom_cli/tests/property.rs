// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! Property-based testing (26.3): `try many random … check that …` runs on
//! `lagom test`, samples every binding per trial, and reports the sampled
//! counterexample on failure.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn lagom(args: &[&str]) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe).args(args).output().expect("run lagom");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .replace("\r\n", "\n"),
    )
}

fn write(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_property_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// A property that holds over every sampled pair passes.
#[test]
fn a_holding_property_passes() {
    let src = r#"test "addition is commutative"
  try many random n from 1 to 100, m from 1 to 100
    check that n plus m is equal to m plus n
"#;
    let path = write(src);
    let (code, text) = lagom(&["test", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("PASS  addition is commutative"), "{text}");
    assert!(text.contains("1 passed, 0 failed"), "{text}");
}

/// A failing property names the sampled inputs that broke it.
#[test]
fn a_failing_property_reports_the_counterexample() {
    let src = r#"test "small numbers only"
  try many random n from 1 to 10
    check that n is less than 5
"#;
    let path = write(src);
    let (code, text) = lagom(&["test", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("FAIL  small numbers only"), "{text}");
    assert!(text.contains("counterexample: n = "), "{text}");
    assert!(text.contains("1 failed"), "{text}");
}

/// The trial count can be chosen; `many` means the default.
#[test]
fn a_chosen_trial_count_runs() {
    let src = r#"test "three trials"
  try 3 random n from 1 to 2
    check that n is at least 1
"#;
    let path = write(src);
    let (code, text) = lagom(&["test", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("PASS  three trials"), "{text}");
}

/// Properties are test-only: the released program never carries the sampler.
#[test]
fn a_property_outside_a_test_is_refused() {
    let src = r#"function f
  try many random n from 1 to 10
    say n
"#;
    let path = write(src);
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("\"E0414\""), "{text}");
}

/// Zero trials would prove nothing.
#[test]
fn a_zero_trial_property_is_refused() {
    let src = r#"test "nothing"
  try 0 random n from 1 to 10
    check that n is at least 1
"#;
    let path = write(src);
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("\"E0412\""), "{text}");
}

/// The formatter keeps the property header and body intact.
#[test]
fn fmt_preserves_a_property() {
    let src = r#"test "addition is commutative"
  try 10 random n from 1 to 100, m from 1 to 100
    check that n plus m is equal to m plus n
"#;
    let path = write(src);
    let (code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{formatted}");
    assert!(
        formatted.contains("try 10 random n from 1 to 100, m from 1 to 100"),
        "{formatted}"
    );
    let again = write(&formatted);
    let (check_code, text) = lagom(&["test", again.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&again);
    assert_eq!(check_code, 0, "formatted output must still pass:\n{text}");
}
