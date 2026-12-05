// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The `unsafe because` lint (00 §18.1, the M3 gate's third clause): an
//! `unsafe` region is accountable. The checker refuses one with no
//! justification — a lint-*error*, so every compile path rejects it, not just
//! a CI job — and accepts one that carries a quoted reason. The region has no
//! runtime representation in this slice; the raw-operation surface lands with
//! FFI, and the contract it will be gated by is proven here.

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
        "lagom_because_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// The gate's shape: `unsafe` with no `because` does not compile, through the
/// ordinary `lagom check` path a student or an editor uses.
#[test]
fn unsafe_without_a_reason_is_refused() {
    let path = write("unsafe\n    say \"raw\"\n");
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "an unaccountable `unsafe` must not check:\n{text}");
    assert!(text.contains("does not say why"), "{text}");
}

/// The refusal is a compiler diagnostic with a stable code and a teaching
/// page — the explain ledger (`every_emitted_code_has_a_page`) sweeps the
/// source for the literal, and this proves the user-facing half.
#[test]
fn the_refusal_is_a_coded_compiler_error_with_a_page() {
    let path = write("unsafe\n    say \"raw\"\n");
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("\"E0401\""),
        "the machine surface names the code:\n{text}"
    );
    let (page_code, page) = lagom(&["explain", "E0401"]);
    assert_eq!(page_code, 0, "{page}");
    assert!(page.contains("unsafe"), "{page}");
}

/// A reasoned region checks, runs on the native backend, and the formatter
/// preserves the justification (a lossy formatter would eat the contract).
#[test]
fn a_reasoned_region_checks_runs_and_keeps_its_reason() {
    let src = "unsafe because calling a C function that needs a raw buffer\n    say \"raw\"\n";
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    assert_eq!(code, 0, "a reasoned region must run:\n{text}");
    assert!(text.contains("raw"), "{text}");
    let (fmt_code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(fmt_code, 0, "{formatted}");
    assert!(
        formatted.contains("unsafe because calling a C function that needs a raw buffer"),
        "the formatter keeps the justification:\n{formatted}"
    );
}
