// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! Value-level comptime (16.2, D-33's M3 tier): `at compile time` regions run
//! while compiling, their exported scalars are embedded in the program, a
//! region failure fails the build, and runtime never repeats the work.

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
        "lagom_comptime_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

/// A function declared inside the region computes a value the program embeds.
#[test]
fn a_comptime_function_computes_an_embedded_constant() {
    let src = r#"at compile time
  function triple
    takes a number called n
    returns a number
    gives back n * 3

  make limit equal to triple 14

say limit
"#;
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "the comptime region must build:\n{text}");
    assert_eq!(text.trim(), "42", "the constant is embedded:\n{text}");
}

/// The region's work happens once, at compile time: a `say` in the function
/// would print during evaluation, but the run's output must contain only the
/// embedded constant.
#[test]
fn runtime_does_not_repeat_the_compile_time_work() {
    let src = r#"at compile time
  function noisy
    returns a number
    say "computing at compile time"
    gives back 7

  make limit equal to noisy

say limit
"#;
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        text.trim(),
        "7",
        "compile-time output is not program output, and the region is not re-run:\n{text}"
    );
}

/// Text and decimal exports use the same embedding path.
#[test]
fn text_and_decimal_constants_are_embedded() {
    let src = r#"at compile time
  make greeting equal to "hello"
  make ratio equal to 1.5

say greeting
say ratio
"#;
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "hello\n1.5", "{text}");
}

/// A compile-time failure stops the build with a coded diagnostic.
#[test]
fn a_compile_time_failure_fails_the_build() {
    let src = "at compile time\n  make x equal to 1 divided by 0\n\nsay \"should not run\"\n";
    let path = write(src);
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "the build must fail:\n{text}");
    assert!(text.contains("\"E0410\""), "the diagnostic is coded:\n{text}");
    assert!(!text.contains("should not run"), "{text}");
}

/// The constant pool carries lists and maps: the runtime reads the embedded
/// aggregate by index/key without recomputing it.
#[test]
fn list_and_map_constants_are_embedded() {
    let src = r#"at compile time
  make table equal to a list of 1, 2, 3
  make ages equal to a map from "bo" to 30

say table at 1
say ages at "bo"
"#;
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "2\n30", "{text}");
}

/// Structures are outside the constant pool; the refusal is coded and names
/// the embeddable shapes.
#[test]
fn a_structure_export_is_refused() {
    let src = r#"structure point
  has x of type number
  has y of type number

at compile time
  make p equal to a point with x 1 and y 2

say "x"
"#;
    let path = write(src);
    let (code, text) = lagom(&["check", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("list, map, or pair"), "{text}");
}

/// An inferred return from a function without `returns` is permissive in the
/// checker but has no concrete type to embed; the diagnostic names the fix.
#[test]
fn an_unknown_export_type_is_diagnosed() {
    let src = r#"at compile time
  function triple
    takes a number called n
    gives back n * 3

  make limit equal to triple 14

say limit
"#;
    let path = write(src);
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("\"E0411\""), "{text}");
    assert!(text.contains("returns"), "{text}");
}

/// The formatter keeps the region's header, functions, and body, and the
/// output still checks (and therefore still evaluates) cleanly.
#[test]
fn fmt_preserves_the_compile_time_region() {
    let src = r#"at compile time
  function triple
    takes a number called n
    returns a number
    gives back n * 3

  make limit equal to triple 14

say limit
"#;
    let path = write(src);
    let (code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{formatted}");
    assert!(formatted.contains("at compile time"), "{formatted}");
    assert!(formatted.contains("function triple"), "{formatted}");
    assert!(formatted.contains("make limit equal to triple 14"), "{formatted}");
    let again = write(&formatted);
    let (check_code, text) = lagom(&["check", again.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&again);
    assert_eq!(check_code, 0, "formatted output must check:\n{text}");
}
