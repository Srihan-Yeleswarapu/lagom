// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! 17.3, the "being called from C" half of the M3 FFI ship: `export function`
//! declarations become C symbols, `lagom build --library` packages the
//! program and runtime as a shared library with a generated header, and a
//! real C program links and calls it. The build is skipped loudly only where
//! the machine has no C compiler.

use std::fs;
use std::path::PathBuf;
#[cfg(unix)]
use std::path::Path;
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

fn scratch(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_c_library_{label}_{}_{}",
        std::process::id(),
        n
    ));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn library_ext() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(windows) {
        "dll"
    } else {
        "so"
    }
}

#[cfg(unix)]
fn cc() -> Option<&'static str> {
    let out = Command::new("cc").arg("--version").output().ok()?;
    out.status.success().then_some("cc")
}

#[cfg(unix)]
fn validation(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../validation")
        .join(name)
}

/// The whole ship: build the shared library, read the generated header, link
/// a real C harness against it, and check the values it hands back.
///
/// POSIX-only: the harness reaches the library the POSIX way — `-ldemo`
/// (which resolves `libdemo.so`/`.dylib`), `-Wl,-rpath` for the relocated
/// copy, and an extensionless executable. Windows resolves a DLL by the
/// executable's directory and links against an import library, which is a
/// separate story; the library *build* itself is covered above on Windows.
#[cfg(unix)]
#[test]
fn a_c_program_calls_exported_lagom_functions() {
    let Some(cc) = cc() else {
        eprintln!("skipping: no `cc` on PATH, so the C harness cannot be linked");
        return;
    };
    let dir = scratch("harness");
    let lib = dir.join(format!("libdemo.{}", library_ext()));
    let (code, text) = lagom(&[
        "build",
        validation("c_library.lagom").to_str().unwrap(),
        "--library",
        "-o",
        lib.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "the library must build:\n{text}");
    assert!(lib.is_file(), "library missing: {text}");
    let header = dir.join("libdemo.h");
    assert!(header.is_file(), "header missing: {text}");

    let h = fs::read_to_string(&header).expect("read header");
    assert!(
        h.contains("int64_t lagom_add(int64_t p0, int64_t p1);"),
        "the C signature is exact:\n{h}"
    );
    assert!(h.contains("int64_t lagom_answer(void);"), "{h}");
    assert!(
        h.contains("double lagom_scale(double p0, double p1);"),
        "{h}"
    );
    assert!(
        h.contains("char *lagom_shout(const char *p0);"),
        "{h}"
    );
    assert!(
        h.contains("int64_t lagom_point_sum(int64_t p0, int64_t p1);"),
        "{h}"
    );
    assert!(
        h.contains("int64_t lagom_absolute(int64_t p0);"),
        "{h}"
    );
    assert!(h.contains("int64_t lagom_sign(int64_t p0);"), "{h}");
    assert!(
        h.contains("int64_t lagom_name_length(const char *p0);"),
        "{h}"
    );
    assert!(h.contains("int64_t lagom_add_one(int64_t p0);"), "{h}");
    assert!(h.contains("void lagom_free_string(char *s);"), "{h}");

    // The header must parse as C++ too: it is a public interface, and its
    // `extern "C"` guard is the point of the declaration set.
    if let Ok(probe) = Command::new("c++").arg("--version").output() {
        if probe.status.success() {
            let parse = Command::new("c++")
                .args(["-std=c++20", "-fsyntax-only", "-x", "c++"])
                .arg(&header)
                .output()
                .expect("run c++");
            assert!(
                parse.status.success(),
                "the generated header must parse as C++:\n{}",
                String::from_utf8_lossy(&parse.stderr)
            );
        }
    }

    // Relocation: copy the artifact to a fresh directory, link there, and
    // delete the build directory's copy before running. Without an install
    // name/soname the loader would follow the baked absolute path and fail.
    let relocated = dir.join("relocated");
    fs::create_dir_all(&relocated).expect("relocated dir");
    let relocated_lib = relocated.join(format!("libdemo.{}", library_ext()));
    fs::copy(&lib, &relocated_lib).expect("copy library");
    fs::copy(&header, relocated.join("libdemo.h")).expect("copy header");

    let c = relocated.join("harness.c");
    fs::write(
        &c,
        format!(
            "#include <stdio.h>\n#include \"libdemo.h\"\n\nint main(void) {{\n    \
             printf(\"%lld\\n\", (long long)lagom_answer());\n    \
             printf(\"%lld\\n\", (long long)lagom_add(20, 22));\n    \
             printf(\"%.2f\\n\", lagom_scale(1.5, 4.0));\n    \
             printf(\"%lld\\n\", (long long)lagom_point_sum(3, 4));\n    \
             printf(\"%lld\\n\", (long long)lagom_absolute(-42));\n    \
             printf(\"%lld\\n\", (long long)lagom_sign(-5));\n    \
             printf(\"%lld\\n\", (long long)lagom_name_length(\"lagom\"));\n    \
             printf(\"%lld\\n\", (long long)lagom_add_one(41));\n    \
             char *s = lagom_shout(\"world\");\n    \
             printf(\"%s\\n\", s);\n    \
             lagom_free_string(s);\n    \
             return 0;\n}}\n"
        ),
    )
    .expect("write harness");
    let exe = relocated.join("harness");
    let link = Command::new(cc)
        .arg(&c)
        .arg(format!("-I{}", relocated.display()))
        .arg(format!("-L{}", relocated.display()))
        .arg("-ldemo")
        .arg(format!("-Wl,-rpath,{}", relocated.display()))
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("link C harness");
    assert!(
        link.status.success(),
        "the C harness must link against the library:\n{}",
        String::from_utf8_lossy(&link.stderr)
    );
    // Prove the run loads the relocated copy, not the build directory's.
    fs::remove_file(&lib).expect("hide the build-directory library");
    let run = Command::new(&exe).output().expect("run C harness");
    assert!(
        run.status.success(),
        "the C harness must run:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
    assert_eq!(
        stdout, "42\n42\n6.00\n10\n42\n-1\n5\n42\nWORLD\n",
        "C sees the exported values"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// `export` is a declaration, not a separate world: the interpreter runs the
/// same function, and the formatter preserves the keyword. A library-only
/// file still builds an executable with nothing to run.
#[test]
fn exported_functions_are_ordinary_lagom_functions() {
    let dir = scratch("run");
    let src = dir.join("program.lagom");
    fs::write(
        &src,
        "export function twice\n    takes a C number called n\n    returns a C number\n    gives back doubled n\n\nfunction doubled\n    takes a number called n\n    returns a number\n    gives back n times 2\n\nsay twice 21\n",
    )
    .expect("write program");
    let (code, text) = lagom(&["run", src.to_str().unwrap()]);
    assert_eq!(code, 0, "an exported function runs like any other:\n{text}");
    assert!(text.contains("42"), "{text}");

    let (fmt_code, formatted) = lagom(&["fmt", src.to_str().unwrap()]);
    assert_eq!(fmt_code, 0, "{formatted}");
    assert!(
        formatted.contains("export function twice"),
        "the formatter keeps the keyword:\n{formatted}"
    );
    let again = dir.join("again.lagom");
    fs::write(&again, &formatted).expect("write formatted");
    let (check, checked) = lagom(&["check", again.to_str().unwrap()]);
    assert_eq!(check, 0, "formatted export output must check:\n{checked}");
    let _ = fs::remove_dir_all(&dir);
}

/// Can this machine link `-lsqlite3`? A probe keeps the test honest: a real
/// build failure is never mistaken for a missing system library.
#[cfg(unix)]
fn has_sqlite(cc: &str, dir: &Path) -> bool {
    let probe = dir.join("sqlite_probe.c");
    let exe = dir.join("sqlite_probe");
    if fs::write(
        &probe,
        "extern long long sqlite3_libversion_number(void);\nint main(void) { return sqlite3_libversion_number() > 0 ? 0 : 1; }\n",
    )
    .is_err()
    {
        return false;
    }
    Command::new(cc)
        .arg(&probe)
        .arg("-lsqlite3")
        .arg("-o")
        .arg(&exe)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The two halves of the M3 FFI ship compose: an exported function calls out
/// to a declared C library, so the shared library's link line must carry the
/// program's `-l` inputs. Without that, the symbol is undefined at build time.
/// POSIX-only, for the same harness-linking reason as the test above.
#[cfg(unix)]
#[test]
fn an_export_can_call_a_declared_c_library() {
    let Some(cc) = cc() else {
        eprintln!("skipping: no `cc` on PATH");
        return;
    };
    let dir = scratch("callout");
    if !has_sqlite(cc, &dir) {
        eprintln!("skipping: this machine cannot link -lsqlite3");
        return;
    }
    let src = dir.join("callout.lagom");
    fs::write(
        &src,
        "from the C library \"libsqlite3\"\n    function sqlite version\n        is called \"sqlite3_libversion_number\"\n        returns a C number\n\nexport function lagom sqlite version\n    returns a C number\n    unsafe because reading the SQLite library version\n        gives back sqlite version\n",
    )
    .expect("write callout program");
    let lib = dir.join(format!("libcallout.{}", library_ext()));
    let (code, text) = lagom(&[
        "build",
        src.to_str().unwrap(),
        "--library",
        "-o",
        lib.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "an export must be able to call a C library:\n{text}");
    let header = dir.join("libcallout.h");
    let h = fs::read_to_string(&header).expect("read callout header");
    assert!(
        h.contains("int64_t lagom_sqlite_version(void);"),
        "{h}"
    );

    let c = dir.join("callout_harness.c");
    fs::write(
        &c,
        "#include <stdio.h>\n#include \"libcallout.h\"\nint main(void) { printf(\"%lld\\n\", (long long)lagom_sqlite_version()); return 0; }\n",
    )
    .expect("write callout harness");
    let exe = dir.join("callout_harness");
    let link = Command::new(cc)
        .arg(&c)
        .arg(format!("-I{}", dir.display()))
        .arg(format!("-L{}", dir.display()))
        .arg("-lcallout")
        .arg(format!("-Wl,-rpath,{}", dir.display()))
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("link callout harness");
    assert!(
        link.status.success(),
        "the callout harness must link:\n{}",
        String::from_utf8_lossy(&link.stderr)
    );
    let run = Command::new(&exe).output().expect("run callout harness");
    assert!(run.status.success(), "the callout harness must run");
    let version: i64 = String::from_utf8_lossy(&run.stdout)
        .trim()
        .parse()
        .expect("an SQLite version number");
    assert!(version > 0, "SQLite reports a version: {version}");
    let _ = fs::remove_dir_all(&dir);
}

/// A failed rebuild must not damage the last good artifact, and a failed
/// first build must not leave a header or hidden staging files behind.
#[test]
fn a_failed_rebuild_keeps_the_previous_library() {
    let dir = scratch("rebuild");
    let good = dir.join("good.lagom");
    fs::write(
        &good,
        "export function lagom answer\n    returns a C number\n    gives back 42\n",
    )
    .expect("write good program");
    let lib = dir.join(format!("libkeep.{}", library_ext()));
    let (code, text) = lagom(&[
        "build",
        good.to_str().unwrap(),
        "--library",
        "-o",
        lib.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "the first build must succeed:\n{text}");
    let before = fs::read(&lib).expect("read library");
    let header = dir.join("libkeep.h");
    let header_before = fs::read(&header).expect("read header");

    // The link, not sema, must be what fails: the declared C library does
    // not exist, so the shared library cannot resolve its symbol.
    let bad = dir.join("bad.lagom");
    fs::write(
        &bad,
        "from the C library \"lagom_missing_library_xyz\"\n    function missing\n        takes a C number called n\n        returns a C number\n\nexport function lagom uses missing\n    takes a C number called n\n    returns a C number\n    unsafe because calling a library that is not installed\n        gives back missing n\n",
    )
    .expect("write bad program");
    let (bad_code, bad_text) = lagom(&[
        "build",
        bad.to_str().unwrap(),
        "--library",
        "-o",
        lib.to_str().unwrap(),
    ]);
    assert_eq!(bad_code, 1, "the missing library must fail the link:\n{bad_text}");
    assert_eq!(
        fs::read(&lib).expect("old library survives"),
        before,
        "a failed rebuild must not replace the previous library"
    );
    assert_eq!(
        fs::read(&header).expect("old header survives"),
        header_before,
        "a failed rebuild must not replace the previous header"
    );
    let leftovers: Vec<String> = fs::read_dir(&dir)
        .expect("read scratch")
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|n| n.ends_with(".tmp") || n.contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "staged files were left: {leftovers:?}");

    // A first failed build has nothing to preserve: it must publish no
    // header and no library at all.
    let fresh = dir.join(format!("libfresh.{}", library_ext()));
    let (fresh_code, fresh_text) = lagom(&[
        "build",
        bad.to_str().unwrap(),
        "--library",
        "-o",
        fresh.to_str().unwrap(),
    ]);
    assert_eq!(fresh_code, 1, "{fresh_text}");
    assert!(
        !dir.join("libfresh.h").exists(),
        "a failed first build must not publish a header"
    );
    assert!(!fresh.exists(), "a failed first build must not write a library");
    let _ = fs::remove_dir_all(&dir);
}

/// The export boundary is checked, not guessed: each refusal names a stable
/// code and a fix, and a library build with no exports refuses instead of
/// writing an empty artifact.
#[test]
fn the_export_boundary_is_checked() {
    let dir = scratch("diagnostics");
    let src = dir.join("bad.lagom");
    fs::write(
        &src,
        "export function risky\n    takes a C number called n\n    returns a C number\n    can fail\n    gives back n\n\nexport function risky list\n    takes a list of numbers called xs\n    returns a C number\n    gives back 0\n\nexport function silent one\n    takes a C number called n\n    gives back n\n\nexport function lagom_free_string\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function rt init once\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function lagom main\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function lagom library init\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function lagom c export_0\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function same name\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function same_name\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function int\n    takes a C number called n\n    returns a C number\n    gives back n\n\nexport function concept\n    takes a C number called n\n    returns a C number\n    gives back n\n",
    )
    .expect("write bad exports");
    let (code, text) = lagom(&["check", "--json", src.to_str().unwrap()]);
    assert_eq!(code, 1, "the bad boundary must not check:\n{text}");
    for expected in ["E0415", "E0416", "E0417", "E0418", "E0419", "E0420"] {
        assert!(text.contains(expected), "missing {expected}:\n{text}");
    }
    // The generated surface is not available as an export name: each of
    // these used to collide with (or override) compiler/runtime code.
    for reserved in ["rt_init_once", "lagom_main", "lagom_library_init", "lagom_c_export_0"] {
        assert!(
            text.contains(reserved),
            "reserved symbol {reserved} must be refused:\n{text}"
        );
    }

    let none = dir.join("none.lagom");
    fs::write(&none, "say 1\n").expect("write plain");
    let out = dir.join(format!("libnone.{}", library_ext()));
    let (run_code, run_text) = lagom(&["run", none.to_str().unwrap(), "--library"]);
    assert_eq!(run_code, 1, "`run --library` is refused");
    assert!(run_text.contains("build <file> --library"), "{run_text}");
    let (build_code, build_text) = lagom(&[
        "build",
        none.to_str().unwrap(),
        "--library",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(build_code, 1, "a library with no exports is refused");
    assert!(build_text.contains("no `export function`"), "{build_text}");
    let _ = fs::remove_dir_all(&dir);
}
