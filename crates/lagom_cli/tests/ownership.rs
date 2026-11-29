// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 9.6's ownership tier through the real CLI: `within owning` is the region
//! where `owned`/`borrowed` transfer modes are in force. The runtime is
//! unchanged (9.1: tiers change annotations and cost, never results), so the
//! checks here are the checker's: an `owned` argument moves, a borrowed
//! parameter cannot be returned, and an owning-tier call needs the region.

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
        "lagom_owning_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

const MEASURE: &str = "function measure\n    takes an owned text called s\n    returns a number\n    within owning\n        gives back size of s\n";

/// The documented shape runs: the region is transparent, the owned parameter
/// receives the value, and the function answers normally.
#[test]
fn owning_region_and_owned_parameter_run() {
    let path = write(&format!(
        "{MEASURE}\nwithin owning\n    make greeting equal to \"hello\"\n    say measure greeting\n"
    ));
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains('5'), "size of hello is 5:\n{text}");
}

/// The move is destructive: using the caller's binding after handing it to an
/// `owned` parameter is a compile error, not a silently shared value.
#[test]
fn an_owned_argument_is_moved() {
    let path = write(&format!(
        "{MEASURE}\nwithin owning\n    make greeting equal to \"hello\"\n    say measure greeting\n    say greeting\n"
    ));
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("given away"), "{text}");
}

/// A borrow cannot escape: returning the borrowed parameter directly is
/// refused (R-7's core rule, checked without lifetime syntax).
#[test]
fn a_borrowed_parameter_cannot_be_returned() {
    let src = "function steal\n    takes a borrowed text called s\n    returns text\n    gives back s\n";
    let path = write(src);
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("borrowed value cannot be given back"), "{text}");
}

/// The modes are region-scoped: calling the function from the student tier is
/// refused rather than silently applying ownership rules out of context.
#[test]
fn an_owning_tier_call_needs_the_region() {
    let path = write(&format!(
        "{MEASURE}\nmake greeting equal to \"hello\"\nsay measure greeting\n"
    ));
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("within owning"), "{text}");
}

/// The formatter is part of the contract: a dropped `owned`/`borrowed` mark
/// would change who owns what, so both the mode and the region survive.
#[test]
fn the_formatter_keeps_modes_and_the_region() {
    let path = write(MEASURE);
    let (code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{formatted}");
    assert!(
        formatted.contains("takes an owned text called s"),
        "the owned mark survives:\n{formatted}"
    );
    assert!(
        formatted.contains("within owning"),
        "the region survives:\n{formatted}"
    );
}
