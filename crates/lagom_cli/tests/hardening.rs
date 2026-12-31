// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Registry and reproducibility hardening: strict names/versions, pinned hashes, workspace conflicts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn base(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_hardening_{tag}_{}_{}",
        std::process::id(),
        n
    ));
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

fn project(root: &Path) -> PathBuf {
    let dir = root.join("player");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.lagom"), "say suit name 1\n").unwrap();
    fs::write(
        dir.join("Lagom.toml"),
        "[package]\nname = \"player\"\nversion = \"0.1.0\"\n\n[dependencies]\n",
    )
    .unwrap();
    dir
}

const CARDS_V1: &str = "function suit name\n    takes number called index\n    returns text\n    make suits equal to a list of \"hearts\", \"diamonds\"\n    gives back suits at index\n";

#[test]
fn dependency_names_cannot_escape_the_vendor_directory() {
    let root = base("traversal");
    let escaped = root.parent().unwrap().join(format!(
        "lagom_escaped_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&escaped);
    let app = project(&root);
    // regression: the old vulnerable join was `.lagom/../lagom_escaped`
    let sentinel = app.join("lagom_escaped");
    fs::create_dir_all(&sentinel).unwrap();
    fs::write(sentinel.join("keep.txt"), "keep").unwrap();
    let mut manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    manifest.push_str("../lagom_escaped = \"git+file:///does/not/exist\"\n");
    fs::write(app.join("Lagom.toml"), manifest).unwrap();

    let (code, out) = run_in(&app, &["build"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not a valid package name"), "{out}");
    assert!(
        sentinel.join("keep.txt").exists(),
        "the traversal target must not be deleted: {out}"
    );
    assert!(
        !escaped.exists(),
        "a dependency name must never create anything at {}",
        escaped.display()
    );
    assert!(!app.join(".lagom").exists(), "{out}");

    let (code, out) = run_in(&app, &["remove", "../lagom_escaped"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not a valid package name"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn package_names_are_closed_over_identifiers() {
    let root = base("names");
    let app = project(&root);
    let before = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    for name in ["a=b", "#x", "two words", "../up"] {
        let (code, out) = run_in(&app, &["add", name, "0.1.0"], None);
        assert_eq!(code, 1, "{name}: {out}");
        assert!(out.contains("not a valid package name"), "{name}: {out}");
    }
    let after = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert_eq!(before, after, "a refused add must not touch the manifest");
    assert!(!app.join("Lagom.lock").exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn publishing_rejects_a_traversing_name() {
    let root = base("publish_traversal");
    let registry = root.join("registry");
    let lib = root.join("lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(
        lib.join("Lagom.toml"),
        "[package]\nname = \"../lagom_pub_escape\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(lib.join("lib.lagom"), "say 1\n").unwrap();

    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not a valid package name"), "{out}");
    assert!(!registry.join("lagom_pub_escape-0.1.0").exists());
    assert!(!registry.join("lagom_pub_escape.json").exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prerelease_versions_are_refused_at_publish_and_add() {
    let root = base("prerelease");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0-rc1", CARDS_V1);
    let (code, out) = run_in(
        &lib,
        &["publish", "--registry", registry.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Prerelease"), "{out}");

    let consumer = project(&root);
    let (code, out) = run_in(&consumer, &["add", "cards", "0.1.0-rc1"], Some(&registry));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Prerelease"), "{out}");
    let manifest = fs::read_to_string(consumer.join("Lagom.toml")).unwrap();
    assert!(!manifest.contains("cards"), "{manifest}");
    assert!(!consumer.join(".lagom").exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_lock_pins_the_version_and_pack_content() {
    let root = base("pinning");
    let registry = root.join("registry");
    let lib = library(&root, "cards", "0.1.0", CARDS_V1);
    let reg = registry.to_str().unwrap();
    let (code, out) = run_in(&lib, &["publish", "--registry", reg], None);
    assert_eq!(code, 0, "{out}");

    let consumer = project(&root);
    let (code, out) = run_in(&consumer, &["add", "cards", "0.1.0"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    let lock = fs::read_to_string(consumer.join("Lagom.lock")).unwrap();
    assert!(lock.contains("cards = \"0.1.0@sha256:"), "{lock}");

    fs::write(consumer.join(".lagom/cards-0.1.0/cards.lagom"), "say 99\n").unwrap();
    let (code, out) = run_in(&consumer, &["run"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("diamonds"), "{out}");
    let repaired = fs::read_to_string(consumer.join(".lagom/cards-0.1.0/cards.lagom")).unwrap();
    assert_eq!(repaired, CARDS_V1, "the pinned bytes must be restored");

    let manifest = fs::read_to_string(consumer.join("Lagom.toml"))
        .unwrap()
        .replace("cards = \"0.1.0\"", "cards = \"0.2.0\"");
    fs::write(consumer.join("Lagom.toml"), manifest).unwrap();
    fs::remove_dir_all(consumer.join(".lagom")).unwrap();
    let (code, out) = run_in(&consumer, &["run"], Some(&registry));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("diamonds"), "{out}");
    assert!(consumer.join(".lagom/cards-0.1.0").is_dir());
    assert!(!consumer.join(".lagom/cards-0.2.0").exists());

    let index_path = registry.join("index/cards.json");
    let index = fs::read_to_string(&index_path).unwrap();
    let hash_start = index.find("sha256:").expect("index hash") + "sha256:".len();
    let hash_end = hash_start + 64;
    let changed = format!(
        "{}{}{}",
        &index[..hash_start],
        "0".repeat(64),
        &index[hash_end..]
    );
    fs::write(&index_path, changed).unwrap();
    fs::remove_dir_all(consumer.join(".lagom")).unwrap();
    let (code, out) = run_in(&consumer, &["run"], Some(&registry));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("registry index now says"), "{out}");
    assert!(!consumer.join(".lagom/cards-0.1.0").exists(), "{out}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn conflicting_workspace_sources_are_refused() {
    let root = base("conflict");
    fs::write(
        root.join("Lagom.toml"),
        "[workspace]\nmembers = [\"app\", \"extra\"]\n",
    )
    .unwrap();
    for (member, source) in [("app", "../one"), ("extra", "../two")] {
        let dir = root.join(member);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Lagom.toml"),
            format!(
                "[package]\nname = \"{member}\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = \"{source}\"\n"
            ),
        )
        .unwrap();
        fs::write(dir.join("main.lagom"), "say 1\n").unwrap();
    }

    let core = root.join("core");
    fs::create_dir_all(&core).unwrap();
    fs::write(core.join("Lagom.toml"), "[package]\nname = \"core\"\n").unwrap();
    fs::write(core.join("core.lagom"), "say 0\n").unwrap();

    let app = root.join("app");
    let (code, out) = run_in(&app, &["add", "core", "../core"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("different sources"), "{out}");
    let manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert!(!manifest.contains("core ="), "{manifest}");

    let three = root.join("three");
    fs::create_dir_all(&three).unwrap();
    fs::write(three.join("Lagom.toml"), "[package]\nname = \"helper\"\n").unwrap();
    let before = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    let (code, out) = run_in(&app, &["add", "helper", "../three"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("different sources"), "{out}");
    let after = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert_eq!(before, after, "a refused add must not rewrite the manifest");
    assert!(after.contains("helper = \"../one\""), "{after}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn audit_flags_unpinned_raw_git_urls() {
    let root = base("audit_git");
    let app = project(&root);
    let mut manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    manifest.push_str("repo = \"https://example.com/x.git\"\n");
    fs::write(app.join("Lagom.toml"), manifest).unwrap();

    let (code, out) = run_in(&app, &["audit"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("git dependency is not pinned"), "{out}");

    let _ = fs::remove_dir_all(&root);
}
