// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The local registry (20.1, 28.4): `lagom publish` writes a
//! content-addressed pack and an index entry; `lagom add`/`lagom build`
//! fetch the pack, verify its SHA-256, and never record a dependency whose
//! pack is missing or tampered with.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn base(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("lagom_registry_{tag}_{}_{}", std::process::id(), n));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run_in(dir: &Path, args: &[&str], registry: Option<&Path>) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lagom"));
    cmd.args(args).current_dir(dir);
    if let Some(registry) = registry {
        cmd.env("LAGOM_REGISTRY", registry);
    }
    let out = cmd.output().expect("run lagom");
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

fn library(root: &Path, name: &str, version: &str, body: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("library dir");
    fs::write(
        dir.join("Lagom.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n[dependencies]\n"),
    )
    .expect("library manifest");
    fs::write(dir.join(format!("{name}.lagom")), body).expect("library source");
    dir
}

const CARDS_V1: &str = "function suit name\n    takes number called index\n    returns text\n    make suits equal to a list of \"hearts\", \"diamonds\"\n    gives back suits at index\n";

/// Publish → add (verified copy) → run, including a fresh checkout that
/// refetches the pack from the registry.
#[test]
fn published_pack_installs_verifies_and_builds() {
    let root = base("e2e");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);

    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("published cards 0.1.0"), "{out}");
    assert!(out.contains("sha256:"), "{out}");
    assert!(registry.join("packs/cards-0.1.0/cards.lagom").exists());
    let index = fs::read_to_string(registry.join("index/cards.json")).unwrap();
    assert!(index.contains("\"0.1.0\""), "{index}");
    assert!(index.contains("sha256:"), "{index}");

    let consumer = root.join("player");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(consumer.join("main.lagom"), "say suit name 1\n").unwrap();

    let (code, out) = run_in(&consumer, &["add", "cards", "0.1.0"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("vendored cards 0.1.0"), "{out}");
    assert!(consumer.join(".lagom/cards-0.1.0/cards.lagom").exists());
    let manifest = fs::read_to_string(consumer.join("Lagom.toml")).unwrap();
    assert!(manifest.contains("cards = \"0.1.0\""), "{manifest}");

    let (code, out) = run_in(&consumer, &["run"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("diamonds"), "{out}");

    // A fresh checkout (the machine-local vendor dir gone) refetches and
    // verifies the same pack.
    fs::remove_dir_all(consumer.join(".lagom")).unwrap();
    let (code, out) = run_in(&consumer, &["run"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("diamonds"), "{out}");
    assert!(consumer.join(".lagom/cards-0.1.0/cards.lagom").exists());

    let _ = fs::remove_dir_all(&root);
}

/// A pack edited after publishing is refused: nothing is copied and nothing
/// is recorded.
#[test]
fn a_tampered_pack_is_refused_and_not_recorded() {
    let root = base("tamper");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);
    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "{out}");

    fs::write(registry.join("packs/cards-0.1.0/cards.lagom"), "say 99\n").unwrap();

    let consumer = root.join("player");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(
        consumer.join("Lagom.toml"),
        "[package]\nname = \"player\"\n\n[dependencies]\n",
    )
    .unwrap();
    let (code, out) = run_in(&consumer, &["add", "cards", "0.1.0"], Some(&registry));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("failed its content check"), "{out}");
    assert!(!consumer.join(".lagom/cards-0.1.0").exists(), "{out}");
    let manifest = fs::read_to_string(consumer.join("Lagom.toml")).unwrap();
    assert!(
        !manifest.contains("cards"),
        "a failed fetch must not record the dependency: {manifest}"
    );

    let _ = fs::remove_dir_all(&root);
}

/// A version is immutable: the same content republishes idempotently,
/// different content under the same version is refused.
#[test]
fn a_version_is_immutable_once_published() {
    let root = base("immutable");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);
    let reg = registry.to_str().unwrap();

    let (code, out) = run_in(&lib, &["publish", "--registry", reg], None);
    assert_eq!(code, 0, "{out}");
    let (code, out) = run_in(&lib, &["publish", "--registry", reg], None);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("already published with the same content"),
        "{out}"
    );

    fs::write(
        lib.join("cards.lagom"),
        "function suit name\n    returns text\n    gives back \"clubs\"\n",
    )
    .unwrap();
    let (code, out) = run_in(&lib, &["publish", "--registry", reg], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("different content"), "{out}");
    assert!(out.contains("bump"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// Asking for a version the registry does not have fails before recording,
/// and names the versions it does have.
#[test]
fn an_unknown_version_fails_without_recording() {
    let root = base("unknown");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);
    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "{out}");

    let consumer = root.join("player");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(
        consumer.join("Lagom.toml"),
        "[package]\nname = \"player\"\n\n[dependencies]\n",
    )
    .unwrap();
    let (code, out) = run_in(&consumer, &["add", "cards", "0.2.0"], Some(&registry));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not version 0.2.0"), "{out}");
    let manifest = fs::read_to_string(consumer.join("Lagom.toml")).unwrap();
    assert!(!manifest.contains("cards"), "{manifest}");

    let _ = fs::remove_dir_all(&root);
}

/// Publishing needs a declared version — a pack without one cannot be
/// addressed by a lock.
#[test]
fn publishing_requires_a_version() {
    let root = base("noversion");
    let lib = root.join("cards");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("Lagom.toml"), "[package]\nname = \"cards\"\n").unwrap();
    fs::write(lib.join("cards.lagom"), "say 1\n").unwrap();
    let registry = root.join("registry");
    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("no `[package] version`"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// `lagom publish` refuses a bare file argument and unknown flags instead of
/// guessing which package was meant.
#[test]
fn publish_rejects_stray_arguments() {
    let root = base("args");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);
    let (code, out) = run_in(&lib, &["publish", "cards.lagom"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("takes no file argument"), "{out}");
    let (code, out) = run_in(&lib, &["publish", "--nope"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("unknown publish flag"), "{out}");
    let _ = fs::remove_dir_all(&root);
}
