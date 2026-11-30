// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom audit` (20.1/28.4): advisory matching over project dependencies and
//! the pin check for git sources.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn audit(dir: &Path, args: &[&str]) -> (i32, String) {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe)
        .arg("audit")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run lagom audit");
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

fn project(name: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_audit_{name}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create project");
    dir
}

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\ncards = \"0.1.0\"\n";
const LOCK: &str = "cards = \"0.1.0\"\n";

/// A matching advisory is a finding and a failed audit.
#[test]
fn a_matching_advisory_fails_the_audit() {
    let dir = project("advisory");
    fs::write(dir.join("Lagom.toml"), MANIFEST).unwrap();
    fs::write(dir.join("Lagom.lock"), LOCK).unwrap();
    fs::write(
        dir.join("advisories.json"),
        r#"[{"id":"LAGOM-2026-0001","package":"cards","affected":"<0.2.0","summary":"bad cards"}]"#,
    )
    .unwrap();
    let (code, text) = audit(&dir, &["--advisories", "advisories.json"]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("cards 0.1.0"), "{text}");
    assert!(text.contains("LAGOM-2026-0001: bad cards"), "{text}");
    assert!(text.contains("1 finding"), "{text}");
}

/// A range that does not include the pinned version is clean.
#[test]
fn a_non_matching_advisory_passes() {
    let dir = project("safe");
    fs::write(dir.join("Lagom.toml"), MANIFEST).unwrap();
    fs::write(dir.join("Lagom.lock"), LOCK).unwrap();
    fs::write(
        dir.join("advisories.json"),
        r#"[{"id":"LAGOM-2026-0002","package":"cards","affected":"<0.1.0","summary":"older"}]"#,
    )
    .unwrap();
    let (code, text) = audit(&dir, &["--advisories", "advisories.json"]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("no advisories"), "{text}");
}

/// A git dependency without a lock pin is a finding even without a feed.
#[test]
fn an_unpinned_git_dependency_fails() {
    let dir = project("unpinned");
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\nrepo = \"git+https://example.com/x\"\n",
    )
    .unwrap();
    let (code, text) = audit(&dir, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("not pinned"), "{text}");
    assert!(text.contains("checking pins only"), "{text}");
}

/// A pinned git dependency passes the pin check, and `*` advisories match it.
#[test]
fn a_pinned_git_dependency_passes_and_wildcard_matches() {
    let dir = project("pinned");
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\nrepo = \"git+https://example.com/x\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("Lagom.lock"),
        "repo = \"git+https://example.com/x@0123456789abcdef0123456789abcdef01234567\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("advisories.json"),
        r#"[{"id":"LAGOM-2026-0003","package":"repo","affected":"*","summary":"all commits"}]"#,
    )
    .unwrap();
    let (code, text) = audit(&dir, &["--advisories", "advisories.json"]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("LAGOM-2026-0003: all commits"), "{text}");
    assert!(!text.contains("not pinned"), "{text}");
}

/// Path dependencies take their version from the dependency's own manifest.
#[test]
fn a_path_dependency_uses_its_package_version() {
    let dir = project("path");
    let dep = dir.join("helpers");
    fs::create_dir_all(&dep).unwrap();
    fs::write(
        dep.join("Lagom.toml"),
        "[package]\nname = \"helpers\"\nversion = \"0.3.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\nhelpers = \"helpers\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("advisories.json"),
        r#"[{"id":"LAGOM-2026-0004","package":"helpers","affected":">=0.3.0","summary":"too new"}]"#,
    )
    .unwrap();
    let (code, text) = audit(&dir, &["--advisories", "advisories.json"]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("helpers 0.3.0"), "{text}");
}

/// 28.3: a dependency that uses `unsafe` must declare it.
#[test]
fn undeclared_unsafe_in_a_dependency_fails() {
    let dir = project("unsafe");
    let dep = dir.join("helpers");
    fs::create_dir_all(&dep).unwrap();
    fs::write(
        dep.join("Lagom.toml"),
        "[package]\nname = \"helpers\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(dep.join("lib.lagom"), "unsafe because testing\n    say 1\n").unwrap();
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\nhelpers = \"helpers\"\n",
    )
    .unwrap();
    let (code, text) = audit(&dir, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("uses `unsafe`"), "{text}");
    assert!(text.contains("contains unsafe = true"), "{text}");
}

/// A registry pack is a real dependency too: its sources are scanned for
/// undeclared `unsafe`, not skipped because it is not a path dependency.
#[test]
fn undeclared_unsafe_in_a_registry_pack_fails() {
    let dir = project("registryunsafe");
    let pack = dir.join(".lagom").join("cards-0.1.0");
    fs::create_dir_all(&pack).unwrap();
    fs::write(
        pack.join("Lagom.toml"),
        "[package]\nname = \"cards\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(pack.join("lib.lagom"), "unsafe because testing\n    say 1\n").unwrap();
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\ncards = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(dir.join("Lagom.lock"), "cards = \"0.1.0\"\n").unwrap();
    let (code, text) = audit(&dir, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("cards 0.1.0"), "{text}");
    assert!(text.contains("uses `unsafe`"), "{text}");
}

/// A declared dependency passes the visibility check.
#[test]
fn declared_unsafe_passes() {
    let dir = project("declared");
    let dep = dir.join("helpers");
    fs::create_dir_all(&dep).unwrap();
    fs::write(
        dep.join("Lagom.toml"),
        "[package]\nname = \"helpers\"\nversion = \"0.1.0\"\ncontains unsafe = true\n",
    )
    .unwrap();
    fs::write(dep.join("lib.lagom"), "unsafe because testing\n    say 1\n").unwrap();
    fs::write(
        dir.join("Lagom.toml"),
        "[dependencies]\nhelpers = \"helpers\"\n",
    )
    .unwrap();
    let (code, text) = audit(&dir, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("no advisories"), "{text}");
}

/// `lagom add` warns when the dependency uses unsafe without declaring it.
#[test]
fn add_warns_about_undeclared_unsafe() {
    let dir = project("addunsafe");
    let dep = dir.join("helpers");
    fs::create_dir_all(&dep).unwrap();
    fs::write(dep.join("Lagom.toml"), "[package]\nname = \"helpers\"\n").unwrap();
    fs::write(dep.join("lib.lagom"), "unsafe because testing\n    say 1\n").unwrap();
    fs::write(dir.join("Lagom.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe)
        .args(["add", "helpers", "helpers"])
        .current_dir(&dir)
        .output()
        .expect("run lagom add");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("warning: helpers uses `unsafe`"), "{text}");
    assert!(text.contains("lagom audit"), "{text}");
}

/// Outside a project there is nothing to audit, and the error says so.
#[test]
fn audit_needs_a_manifest() {
    let dir = project("empty");
    let (code, text) = audit(&dir, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("no Lagom.toml"), "{text}");
}
