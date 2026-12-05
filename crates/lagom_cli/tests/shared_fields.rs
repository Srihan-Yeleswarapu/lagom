// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 14.4's `shared` fields through the real CLI: the method-only access rule
//! is a compile error a student meets with `lagom check`, and the formatter
//! restores the `shared … guarded by a lock` declaration exactly (a lossy
//! formatter would silently drop the protection the type system promises).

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
        "lagom_shared_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

const CLASS: &str = "class tally\n    has shared count of type number guarded by a lock\n    can add one\n        increase count of myself by 1\n";

#[test]
fn outside_access_is_a_compile_error() {
    let path = write(&format!(
        "{CLASS}\nmake t equal to a new tally with count 0\nsay count of t\n"
    ));
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "a shared read outside a method must not check:\n{text}");
    assert!(text.contains("shared field"), "{text}");
}

#[test]
fn the_formatter_keeps_the_shared_guard() {
    let path = write(CLASS);
    let (code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{formatted}");
    assert!(
        formatted.contains("has shared count of type number guarded by a lock"),
        "the shared declaration survives formatting:\n{formatted}"
    );
}
