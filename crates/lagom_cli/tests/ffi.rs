// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The C boundary (17.2, the M3 FFI gate's front half): declarations parse and
//! check, a call runs through the interpreter's dlopen/dlsym bridge, the
//! `unsafe because` gate is enforced, and the formatter preserves the block.
//! Native builds link C calls directly and marshal C strings. The SQLite
//! case is the gate's real library; it is skipped only where the machine has
//! no libsqlite3, and says so.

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
        "lagom_ffi_{}_{}.lagom",
        std::process::id(),
        n
    ));
    fs::write(&path, src).expect("write program");
    path
}

const ABS: &str = r#"from the C library "libc"
  function labs
    takes a C number called n
    returns a C number

make n equal to 0 - 42

unsafe because calling libc for the absolute value
  say labs n
"#;

/// The gate's front half, on a C function every supported platform links: a
/// real `labs(-42)` through the interpreter.
#[test]
fn a_c_call_returns_a_real_value() {
    let path = write(ABS);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "the C call must run:\n{text}");
    assert!(text.contains("42"), "labs(-42) is 42:\n{text}");
}

/// The `unsafe because` gate applies to C calls: the same call outside a
/// region is a coded error with a teaching page (E0408).
#[test]
fn a_c_call_outside_unsafe_is_refused() {
    let src = r#"from the C library "libc"
  function labs
    takes a C number called n
    returns a C number

say labs 42
"#;
    let path = write(src);
    let (code, text) = lagom(&["check", "--json", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 1, "the C call must not check:\n{text}");
    assert!(text.contains("\"E0408\""), "the code is stable:\n{text}");
    let (page_code, page) = lagom(&["explain", "E0408"]);
    assert_eq!(page_code, 0, "{page}");
    assert!(page.contains("C function"), "{page}");
}

/// The formatter preserves the 17.2 surface losslessly: header, optional C
/// symbol, C-typed signature — and the output still checks.
#[test]
fn fmt_preserves_the_c_declaration() {
    let path = write(ABS);
    let (code, formatted) = lagom(&["fmt", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{formatted}");
    assert!(
        formatted.contains("from the C library \"libc\""),
        "{formatted}"
    );
    assert!(formatted.contains("takes a C number called n"), "{formatted}");
    assert!(formatted.contains("returns a C number"), "{formatted}");
    let again = write(&formatted);
    let (check_code, text) = lagom(&["check", again.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&again);
    assert_eq!(check_code, 0, "formatted output must check:\n{text}");
}

/// Native scalar FFI: the build links the declared library and the external
/// call runs in the produced binary (no interpreter involved).
///
/// POSIX-only: a declaration names its library the linker way (`libm`,
/// `libsqlite3`) and the native link line passes `-l<name>`, neither of which
/// Windows' link.exe understands (DLLs are reached through import libraries).
/// The interpreter bridge is cross-platform and covered above.
#[cfg(unix)]
#[test]
fn native_build_runs_scalar_c_calls() {
    let path = write(ABS);
    let out = std::env::temp_dir().join(format!(
        "lagom_ffi_bin_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let (code, text) = lagom(&[
        "build",
        path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "the scalar C call must link:\n{text}");
    let run = Command::new(&out).output().expect("run the built binary");
    let _ = fs::remove_file(&out);
    let printed = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{printed}");
    assert!(printed.contains("42"), "labs(-42) natively:\n{printed}");
}

/// Native decimals cross the C ABI in the right register: `cos 0.0` is 1.
/// POSIX-only for the same linker-naming reason as the scalar test.
#[cfg(unix)]
#[test]
fn native_build_calls_a_decimal_c_function() {
    let src = r#"from the C library "libm"
  function cos
    takes a C decimal called angle
    returns a C decimal

unsafe because calling libm for cosine
  make zero equal to 0
  say cos zero
"#;
    let path = write(src);
    let out = std::env::temp_dir().join(format!(
        "lagom_ffi_cos_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let (code, text) = lagom(&[
        "build",
        path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "the decimal C call must link:\n{text}");
    let run = Command::new(&out).output().expect("run the built binary");
    let _ = fs::remove_file(&out);
    let printed = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{printed}");
    assert!(printed.trim().starts_with('1'), "cos 0.0 natively:\n{printed}");
}

/// C strings cross the native ABI too: a text argument becomes a temporary
/// NUL-terminated copy, and a returned `char *` is copied back into Lagom
/// text. SQLite's source id is the real library's string.
/// POSIX-only for the same linker-naming reason as the scalar test.
#[cfg(unix)]
#[test]
fn native_build_runs_c_string_calls() {
    let src = r#"from the C library "libsqlite3"
  function sqlite source
    is called "sqlite3_sourceid"
    returns a C string

unsafe because reading the SQLite source id
  say sqlite source
"#;
    let path = write(src);
    let out = std::env::temp_dir().join(format!(
        "lagom_ffi_str_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let (code, text) = lagom(&[
        "build",
        path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    let _ = fs::remove_file(&path);
    assert_eq!(code, 0, "the C string call must link:\n{text}");
    let run = Command::new(&out).output().expect("run the built binary");
    let _ = fs::remove_file(&out);
    let printed = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{printed}");
    assert!(
        printed.trim().len() > 20,
        "sqlite3_sourceid natively:\n{printed}"
    );
}

/// The gate's project: `validation/ffi_sqlite.lagom` runs against the real
/// libsqlite3, exercising C strings in both directions (a returned source id
/// and two statement texts) plus SQLite's own completeness verdict. Not every
/// machine installs the library; the test reports the skip by name.
/// POSIX-only: `run` links natively, and a declared `libsqlite3` reaches
/// Windows' linker as `-lsqlite3`, which it does not understand.
#[cfg(unix)]
#[test]
fn sqlite_string_calls_validate_against_libsqlite3() {
    let src = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../validation/ffi_sqlite.lagom"),
    )
    .expect("validation source");
    let path = write(&src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    if text.contains("could not find `sqlite3_sourceid`")
        || text.contains("could not find `sqlite3_complete`")
    {
        eprintln!("skipped: this machine has no libsqlite3");
        return;
    }
    assert_eq!(code, 0, "the SQLite project must run:\n{text}");
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let version: i64 = lines.first().and_then(|l| l.trim().parse().ok()).unwrap_or(-1);
    assert!(version >= 3_000_000, "version line:\n{text}");
    assert!(lines.get(1).is_some_and(|l| l.len() > 20), "source id:\n{text}");
    assert_eq!(lines.get(2).map(|l| l.trim()), Some("1"), "complete SQL:\n{text}");
    assert_eq!(lines.get(3).map(|l| l.trim()), Some("0"), "incomplete SQL:\n{text}");
}

/// The gate's real library: SQLite's version number through libsqlite3. Not
/// every machine installs it; the test reports the skip by name.
/// POSIX-only, for the same linker-naming reason as the scalar test.
#[cfg(unix)]
#[test]
fn sqlite_reports_its_version_through_libsqlite3() {
    let src = r#"from the C library "libsqlite3"
  function sqlite version
    is called "sqlite3_libversion_number"
    returns a C number

unsafe because reading the SQLite library version
  say sqlite version
"#;
    let path = write(src);
    let (code, text) = lagom(&["run", path.to_str().unwrap()]);
    let _ = fs::remove_file(&path);
    if text.contains("could not find `sqlite3_libversion_number`") {
        eprintln!("skipped: this machine has no libsqlite3");
        return;
    }
    assert_eq!(code, 0, "the SQLite call must run:\n{text}");
    let version: i64 = text
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(-1);
    assert!(version >= 3_000_000, "sqlite3_libversion_number:\n{text}");
}
