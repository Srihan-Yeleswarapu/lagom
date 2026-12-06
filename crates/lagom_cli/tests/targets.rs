// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! Cross-target codegen matrix (M3): `lagom build --target <triple>
//! --emit-object` emits an object for the requested architecture and object
//! format. Linking a runnable executable still requires a runtime built for
//! that target, which this test does not pretend to do.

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

fn temp(suffix: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "lagom_target_{}_{}.{suffix}",
        std::process::id(),
        n
    ))
}

fn build_object(target: &str, out: &PathBuf) -> (i32, String) {
    let src = temp("lagom");
    fs::write(&src, "say \"hi\"\n").expect("write program");
    let (code, text) = lagom(&[
        "build",
        src.to_str().unwrap(),
        "--target",
        target,
        "--emit-object",
        "-o",
        out.to_str().unwrap(),
    ]);
    let _ = fs::remove_file(&src);
    (code, text)
}

/// ELF targets: the magic and the machine field match the requested ISA.
#[test]
fn linux_objects_have_the_requested_elf_machine() {
    for (target, machine) in [
        ("x86_64-unknown-linux-gnu", 62u16),
        ("aarch64-unknown-linux-gnu", 183u16),
    ] {
        let out = temp("o");
        let (code, text) = build_object(target, &out);
        let bytes = fs::read(&out).unwrap_or_default();
        let _ = fs::remove_file(&out);
        assert_eq!(code, 0, "{target}: {text}");
        assert!(bytes.starts_with(b"\x7fELF"), "{target}: not ELF");
        assert!(bytes.len() > 20, "{target}: truncated object");
        let got = u16::from_le_bytes([bytes[18], bytes[19]]);
        assert_eq!(got, machine, "{target}: wrong e_machine");
    }
}

/// Mach-O targets: the magic and cputype match the requested ISA.
#[test]
fn darwin_objects_have_the_requested_macho_cputype() {
    for (target, cputype) in [
        ("x86_64-apple-darwin", 0x0100_0007u32),
        ("aarch64-apple-darwin", 0x0100_000cu32),
    ] {
        let out = temp("o");
        let (code, text) = build_object(target, &out);
        let bytes = fs::read(&out).unwrap_or_default();
        let _ = fs::remove_file(&out);
        assert_eq!(code, 0, "{target}: {text}");
        assert_eq!(
            &bytes[..4],
            &[0xcf, 0xfa, 0xed, 0xfe],
            "{target}: not 64-bit little-endian Mach-O"
        );
        let got = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        assert_eq!(got, cputype, "{target}: wrong cputype");
    }
}

/// Windows COFF objects carry the requested machine field.
#[test]
fn windows_objects_use_coff() {
    let out = temp("obj");
    let (code, text) = build_object("x86_64-pc-windows-msvc", &out);
    let bytes = fs::read(&out).unwrap_or_default();
    let _ = fs::remove_file(&out);
    assert_eq!(code, 0, "{text}");
    assert!(bytes.len() > 20, "truncated COFF object");
    let machine = u16::from_le_bytes([bytes[0], bytes[1]]);
    assert_eq!(machine, 0x8664, "wrong COFF machine");
}

/// AArch64 Windows is an upstream Cranelift gap: a clean error, not a panic.
#[test]
fn aarch64_windows_is_refused_cleanly() {
    let out = temp("obj");
    let (code, text) = build_object("aarch64-pc-windows-msvc", &out);
    let _ = fs::remove_file(&out);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("does not support"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
}

/// A target's standard library decides whether a cross executable can be
/// linked; skip honestly when it is not installed. `rustc --print
/// target-libdir` succeeds and prints a path even for a target whose std was
/// never installed, so the directory's `libstd` rlib is the real check.
fn target_std_installed(triple: &str) -> bool {
    let Ok(out) = Command::new("rustc")
        .args(["--print", "target-libdir", "--target", triple])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let libdir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    std::fs::read_dir(libdir)
        .map(|entries| {
            entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("libstd-") && name.ends_with(".rlib")
            })
        })
        .unwrap_or(false)
}

/// A cross macOS executable links through the target's runtime and carries
/// the requested architecture in its Mach-O header. It is not executed:
/// this machine has no Rosetta.
#[test]
fn darwin_cross_executable_links() {
    // Linking a Mach-O needs Apple's linker, which only a macOS host has;
    // having the target's std installed (for `cargo check`) is not enough.
    if !cfg!(target_os = "macos") {
        eprintln!("skipping: cross-linking Darwin needs a macOS host");
        return;
    }
    if !target_std_installed("x86_64-apple-darwin") {
        eprintln!("skipping: x86_64-apple-darwin std is not installed");
        return;
    }
    let src = temp("lagom");
    let out = temp("exe");
    fs::write(&src, "say \"hi\"\n").unwrap();
    let (code, text) = lagom(&[
        "build",
        src.to_str().unwrap(),
        "--target",
        "x86_64-apple-darwin",
        "-o",
        out.to_str().unwrap(),
    ]);
    let bytes = fs::read(&out).unwrap_or_default();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
    assert_eq!(code, 0, "{text}");
    assert_eq!(&bytes[..4], &[0xcf, 0xfa, 0xed, 0xfe], "not Mach-O");
    let cputype = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let filetype = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    assert_eq!(cputype, 0x0100_0007, "wrong cputype");
    assert_eq!(filetype, 2, "not an executable");
}

/// Whether this host can execute an x86_64 macOS binary without asking
/// macOS to install anything. On Apple Silicon that means Rosetta's package
/// receipt exists; asking `pkgutil` is inert, whereas probing with
/// `arch -x86_64` makes macOS show the Rosetta installation prompt. The
/// `oah` directory is not a reliable signal — it can exist with only the
/// Linux translation files. An Intel Mac runs x86_64 natively.
fn can_run_x86_64_macos() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    if cfg!(target_arch = "x86_64") {
        return true;
    }
    if cfg!(target_arch = "aarch64") {
        return Command::new("pkgutil")
            .args(["--pkg-info", "com.apple.pkg.RosettaUpdateAuto"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    }
    false
}

/// The full cross-compilation proof: build for x86_64 and execute it. Skips
/// honestly on machines without the target std or a way to run an Intel
/// binary (this arm64 Mac has no Rosetta installed).
#[test]
fn darwin_cross_executable_runs_on_a_foreign_runner() {
    if !target_std_installed("x86_64-apple-darwin") || !can_run_x86_64_macos() {
        eprintln!("skipping: x86_64 std or an x86_64 runner is unavailable");
        return;
    }
    let src = temp("lagom");
    let out = temp("exe");
    fs::write(&src, "say \"cross hello\"\n").unwrap();
    let (code, text) = lagom(&[
        "build",
        src.to_str().unwrap(),
        "--target",
        "x86_64-apple-darwin",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{text}");
    let run = Command::new(&out).output().expect("run cross binary");
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
        "cross hello\n"
    );
}

/// `lagom run` cannot execute a binary it cannot link.
#[test]
fn run_refuses_a_cross_target() {
    let src = temp("lagom");
    fs::write(&src, "say \"hi\"\n").unwrap();
    let (code, text) = lagom(&[
        "run",
        src.to_str().unwrap(),
        "--target",
        "x86_64-unknown-linux-gnu",
    ]);
    let _ = fs::remove_file(&src);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("cannot execute a cross-target binary"), "{text}");
    assert!(text.contains("--target"), "{text}");
}
