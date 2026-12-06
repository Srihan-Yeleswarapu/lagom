// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom bind` (17.2): clang's AST becomes Lagom C declarations for the
//! signatures the FFI can carry, and the emitted file checks cleanly. Tests
//! skip when clang is unavailable; the tool itself reports that case.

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

fn write_header(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_bind_{}_{}.h",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write header");
    path
}

fn write_lagom(src: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path: PathBuf = std::env::temp_dir().join(format!(
        "lagom_bind_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write lagom");
    path
}

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

/// A representative header: supported scalars and strings emit; `float`,
/// other pointers, and void returns are skipped with reasons.
#[test]
fn bind_emits_supported_signatures_and_checks_clean() {
    if !clang_available() {
        eprintln!("skipping: clang is not installed");
        return;
    }
    let header = write_header(
        r#"int add_numbers(int a, int b);
double scale(double value);
const char *greet(const char *name);
void reset(void);
int takes_ptr(int *p);
float half(float x);
"#,
    );
    let out = header.with_extension("lagom");
    let (code, text) = lagom(&[
        "bind",
        header.to_str().unwrap(),
        "--library",
        "sample",
        "-o",
        out.to_str().unwrap(),
    ]);
    let generated = fs::read_to_string(&out).unwrap_or_default();
    let _ = fs::remove_file(&header);
    let _ = fs::remove_file(&out);
    assert_eq!(code, 0, "{text}");
    assert!(generated.contains("from the C library \"sample\""), "{generated}");
    assert!(generated.contains("function add_numbers"), "{generated}");
    assert!(generated.contains("takes a C number called a"), "{generated}");
    assert!(generated.contains("returns a C decimal"), "{generated}");
    assert!(generated.contains("takes a C string called name"), "{generated}");
    assert!(generated.contains("returns a C string"), "{generated}");
    assert!(!generated.contains("function reset"), "{generated}");
    assert!(!generated.contains("function takes_ptr"), "{generated}");
    assert!(!generated.contains("function half"), "{generated}");

    // The emitted declarations are ordinary Lagom: they must check.
    let path = write_lagom(&generated);
    let (check_code, check_text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(check_code, 0, "generated file must check:\n{check_text}");
}

/// Typedefs are resolved (clang's desugared types), so a header using them
/// still emits useful declarations.
#[test]
fn bind_resolves_typedefs() {
    if !clang_available() {
        eprintln!("skipping: clang is not installed");
        return;
    }
    let header = write_header(
        "typedef long long my_int;\ntypedef const char *my_text;\nmy_int use_typedef(my_int n);\nmy_text get_text(void);\n",
    );
    let (code, text) = lagom(&["bind", header.to_str().unwrap()]);
    let _ = fs::remove_file(&header);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("function use_typedef"), "{text}");
    assert!(text.contains("takes a C number called n"), "{text}");
    assert!(text.contains("function get_text"), "{text}");
    assert!(text.contains("returns a C string"), "{text}");
}

/// `--allow` narrows a large header to the symbols a program needs.
#[test]
fn allow_filters_the_symbols() {
    if !clang_available() {
        eprintln!("skipping: clang is not installed");
        return;
    }
    let header = write_header("int alpha_one(int a);\nint beta_two(int b);\n");
    let (code, text) = lagom(&[
        "bind",
        header.to_str().unwrap(),
        "--allow",
        "alpha_",
    ]);
    let _ = fs::remove_file(&header);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("function alpha_one"), "{text}");
    assert!(!text.contains("function beta_two"), "{text}");
}

/// `-o` writes the declarations and reports the count.
#[test]
fn output_file_is_written() {
    if !clang_available() {
        eprintln!("skipping: clang is not installed");
        return;
    }
    let header = write_header("int one(int a);\n");
    let out = header.with_extension("lagom");
    let (code, text) = lagom(&[
        "bind",
        header.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    let generated = fs::read_to_string(&out).unwrap_or_default();
    let _ = fs::remove_file(&header);
    let _ = fs::remove_file(&out);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("wrote 1 declaration"), "{text}");
    assert!(generated.contains("function one"), "{generated}");
}

/// A header with nothing the FFI can carry fails with an explanation.
#[test]
fn a_header_without_supported_functions_fails() {
    if !clang_available() {
        eprintln!("skipping: clang is not installed");
        return;
    }
    let header = write_header("void nothing(void);\nint takes_ptr(int *p);\n");
    let (code, text) = lagom(&["bind", header.to_str().unwrap()]);
    let _ = fs::remove_file(&header);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("no C functions"), "{text}");
}

/// A missing header is a usage error, not a clang error.
#[test]
fn a_missing_header_is_reported() {
    let (code, text) = lagom(&["bind", "/tmp/lagom_bind_missing_header.h"]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("no such header"), "{text}");
}
