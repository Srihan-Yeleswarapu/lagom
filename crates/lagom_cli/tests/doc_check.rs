// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom doc --check` regressions (D-40): examples must check and wrong or missing pins must fail.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn check(src: &str) -> (i32, String) {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("lagom_doccheck_{}_{}", std::process::id(), n));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let path: PathBuf = dir.join("doc.lagom");
    fs::write(&path, src).expect("write doc file");
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe)
        .args(["doc", "--check"])
        .arg(&path)
        .current_dir(&dir)
        .output()
        .expect("run lagom doc --check");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    (out.status.code().unwrap_or(-1), text)
}

const DOUBLE_FN: &str = "\
function double
    takes number called n
    returns a number
    gives back n times 2
";

#[test]
fn make_example_pins_the_bound_value() {
    let (code, out) = check(&format!(
        "## Doubles n.\n## >>> make x equal to double 2\n## = 4\n{DOUBLE_FN}"
    ));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("1 example(s) ok"), "{out}");
}

#[test]
fn say_example_pins_the_printed_output() {
    let (code, out) = check(&format!(
        "## Greets loudly.\n## >>> say double 21\n## = 42\n{DOUBLE_FN}"
    ));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn consecutive_gtgtgt_lines_are_one_example() {
    let (code, out) = check(&format!(
        "## Chain.\n## >>> make base equal to 10\n## >>> make grown equal to base times 3\n## = 30\n{DOUBLE_FN}"
    ));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn unpinned_example_still_must_run() {
    let (code, out) = check(&format!(
        "## Runs.\n## >>> make x equal to double 2\n{DOUBLE_FN}"
    ));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn wrong_pinned_value_fails() {
    let (code, out) = check(&format!(
        "## Doubles n.\n## >>> make x equal to double 2\n## = 5\n{DOUBLE_FN}"
    ));
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("value mismatch"), "{out}");
    assert!(out.contains("\"5\""), "{out}");
    assert!(out.contains("\"4\""), "{out}");
}

#[test]
fn wrong_pinned_output_fails() {
    let (code, out) = check(&format!(
        "## Greets loudly.\n## >>> say double 21\n## = 43\n{DOUBLE_FN}"
    ));
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("output mismatch"), "{out}");
}

#[test]
fn pin_on_silent_example_fails_loudly() {
    let (code, out) = check(&format!(
        "## Silent.\n## >>> double 2\n## = 4\n{DOUBLE_FN}"
    ));
    assert_ne!(code, 0, "{out}");
    assert!(
        out.contains("prints nothing and binds nothing"),
        "{out}"
    );
}

#[test]
fn stray_equals_line_fails_loudly() {
    let (code, out) = check(&format!("## Stray.\n## = 4\n{DOUBLE_FN}"));
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("no `## >>>` example above it"), "{out}");
}

#[test]
fn uncompilable_example_fails_with_student_diagnostics() {
    let (code, out) = check("## Bad name.\n## >>> say scoer\n");
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("does not compile"), "{out}");
    assert!(out.contains("scoer"), "{out}");
    assert!(out.contains("I do not know what"), "{out}");
}

#[test]
fn file_itself_must_compile_first() {
    let (code, out) = check(&format!(
        "## Doubles n.\n## >>> make x equal to double 2\n## = 4\nfunction double\n    takes number called n\n    gives back n times 2\n    say scoer\n"
    ));
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("does not compile"), "{out}");
}
