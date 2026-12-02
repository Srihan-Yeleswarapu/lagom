// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! Workspaces (20.2): a root `[workspace] members = [...]` owns one
//! `Lagom.lock` and one `.lagom/`; each member keeps its own manifest and
//! sources, resolves path dependencies from its own directory, and builds
//! as the same package it would be outside a workspace.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn base(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "lagom_workspace_{tag}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run_in(dir: &Path, args: &[&str]) -> (i32, String) {
    run_in_env(dir, args, &[])
}

fn run_in_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lagom"));
    cmd.args(args).current_dir(dir);
    for (key, value) in env {
        cmd.env(key, value);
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

fn write_member(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("member dir");
    fs::write(
        dir.join("Lagom.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n"),
    )
    .expect("member manifest");
    dir
}

fn write_workspace(root: &Path, members: &[&str]) {
    let list = members
        .iter()
        .map(|m| format!("\"{m}\""))
        .collect::<Vec<_>>()
        .join(", ");
    // The trailing comment on the header is ordinary TOML; a workspace
    // parser must still see the table.
    fs::write(
        root.join("Lagom.toml"),
        format!("[workspace] # shared\nmembers = [{list}]\n"),
    )
    .expect("workspace manifest");
}

/// The shared lock and the member-relative path dependency: add from the
/// member writes the member's manifest and the root's lock; run merges both
/// members' sources.
#[test]
fn members_share_one_lock_and_path_dependencies_resolve_from_the_member() {
    let root = base("shared");
    write_workspace(&root, &["core", "app"]);
    let core = write_member(&root, "core");
    fs::write(
        core.join("core.lagom"),
        "function twice\n    takes number called n\n    returns number\n    gives back n times 2\n",
    )
    .unwrap();
    let app = write_member(&root, "app");
    fs::write(app.join("main.lagom"), "say twice 21\n").unwrap();

    let (code, out) = run_in(&app, &["add", "core", "../core"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("added core (../core)"), "{out}");

    let manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert!(manifest.contains("core = \"../core\""), "{manifest}");
    let lock = fs::read_to_string(root.join("Lagom.lock")).expect("the root lock");
    assert!(lock.contains("core = \"../core\""), "{lock}");
    assert!(
        !app.join("Lagom.lock").exists(),
        "a member must not grow its own lock inside a workspace"
    );

    let (code, out) = run_in(&app, &["run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("42"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// A virtual root is not a package: run/build/test name the members instead
/// of reporting a missing `main.lagom`. An explicit file still compiles.
#[test]
fn a_virtual_root_points_at_the_members() {
    let root = base("virtual");
    write_workspace(&root, &["core", "app"]);
    write_member(&root, "core");
    let app = write_member(&root, "app");
    fs::write(app.join("hello.lagom"), "say 1\n").unwrap();

    let (code, out) = run_in(&root, &["run"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("workspace root"), "{out}");
    assert!(out.contains("cd core && lagom <command>"), "{out}");
    assert!(out.contains("cd app && lagom <command>"), "{out}");

    let (code, out) = run_in(&root, &["test"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("workspace root"), "{out}");

    let (code, out) = run_in(&root, &["audit"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("workspace root"), "{out}");

    let (code, out) = run_in(&root, &["run", "app/hello.lagom"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.trim().ends_with('1'), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// `lagom test` merges the member's dependencies, exactly like run/build:
/// a test may call the dependency it declares.
#[test]
fn tests_see_the_members_dependencies() {
    let root = base("testmerge");
    write_workspace(&root, &["core", "app"]);
    let core = write_member(&root, "core");
    fs::write(
        core.join("core.lagom"),
        "function twice\n    takes number called n\n    returns number\n    gives back n times 2\n",
    )
    .unwrap();
    let app = write_member(&root, "app");
    fs::write(app.join("Lagom.toml"), {
        let mut manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
        manifest.push_str("core = \"../core\"\n");
        manifest
    })
    .unwrap();
    fs::write(
        app.join("main.lagom"),
        "test \"the dependency is visible\"\n    check that twice 21 is equal to 42\n",
    )
    .unwrap();

    let (code, out) = run_in(&app, &["test"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("PASS  the dependency is visible"), "{out}");
    assert!(out.contains("1 passed, 0 failed"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// Removing a dependency from one member keeps the pin while another member
/// still declares it — a shared lock is the union of the members' manifests.
#[test]
fn removing_from_one_member_keeps_another_members_pin() {
    let root = base("union");
    write_workspace(&root, &["core", "app", "extra"]);
    let core = write_member(&root, "core");
    fs::write(core.join("core.lagom"), "say 0\n").unwrap();
    let app = write_member(&root, "app");
    let extra = write_member(&root, "extra");
    fs::write(app.join("main.lagom"), "say 1\n").unwrap();
    fs::write(extra.join("main.lagom"), "say 2\n").unwrap();

    for dir in [&app, &extra] {
        let (code, out) = run_in(dir, &["add", "core", "../core"]);
        assert_eq!(code, 0, "{out}");
    }
    let lock = fs::read_to_string(root.join("Lagom.lock")).unwrap();
    assert!(lock.contains("core = \"../core\""), "{lock}");

    let (code, out) = run_in(&app, &["remove", "core"]);
    assert_eq!(code, 0, "{out}");
    let lock = fs::read_to_string(root.join("Lagom.lock")).unwrap();
    assert!(
        lock.contains("core = \"../core\""),
        "extra still declares core, so its pin must survive:\n{lock}"
    );

    let (code, out) = run_in(&extra, &["remove", "core"]);
    assert_eq!(code, 0, "{out}");
    let lock = fs::read_to_string(root.join("Lagom.lock")).unwrap();
    assert!(
        !lock.contains("core ="),
        "the last declaration removes it:\n{lock}"
    );

    let _ = fs::remove_dir_all(&root);
}

/// TOML comments are not part of a table header or a dependency value: they
/// must neither hide the table nor become part of the source.
#[test]
fn comments_in_the_dependency_table_are_ignored() {
    let root = base("comments");
    let lib = write_member(&root, "lib");
    fs::write(
        lib.join("lib.lagom"),
        "function twice\n    takes number called n\n    returns number\n    gives back n times 2\n",
    )
    .unwrap();
    let app = write_member(&root, "app");
    fs::write(
        app.join("Lagom.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies] # deps\nlib = \"../lib\" # local\n",
    )
    .unwrap();
    fs::write(app.join("main.lagom"), "say twice 21\n").unwrap();

    let (code, out) = run_in(&app, &["run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.trim().ends_with("42"), "{out}");

    // Rewriting the commented table must recognize it, not append a second
    // `[dependencies]` header (which would be invalid TOML).
    let (code, out) = run_in(&app, &["add", "lib", "../lib"]);
    assert_eq!(code, 0, "{out}");
    let manifest = fs::read_to_string(app.join("Lagom.toml")).unwrap();
    assert_eq!(manifest.matches("[dependencies]").count(), 1, "{manifest}");
    assert!(manifest.contains("[dependencies] # deps"), "{manifest}");

    let (code, out) = run_in(&app, &["run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.trim().ends_with("42"), "{out}");

    let _ = fs::remove_dir_all(&root);
}

/// Removing a shared git dependency from one member keeps the clone another
/// member still needs; the last declaration removes it.
#[test]
fn removing_a_shared_git_dependency_keeps_the_clone() {
    let root = base("sharedclone");
    write_workspace(&root, &["app", "extra"]);
    let app = write_member(&root, "app");
    let extra = write_member(&root, "extra");
    let source = "git+https://example.com/repo";
    for dir in [&app, &extra] {
        let mut manifest = fs::read_to_string(dir.join("Lagom.toml")).unwrap();
        manifest.push_str(&format!("repo = \"{source}\"\n"));
        fs::write(dir.join("Lagom.toml"), manifest).unwrap();
        fs::write(dir.join("main.lagom"), "say 1\n").unwrap();
    }
    let sha = "0123456789abcdef0123456789abcdef01234567";
    fs::write(
        root.join("Lagom.lock"),
        format!("repo = \"{source}@{sha}\"\n"),
    )
    .unwrap();
    let clone = root.join(".lagom/repo");
    fs::create_dir_all(&clone).unwrap();
    fs::write(clone.join("keep.txt"), "keep").unwrap();

    let (code, out) = run_in(&app, &["remove", "repo"]);
    assert_eq!(code, 0, "{out}");
    let lock = fs::read_to_string(root.join("Lagom.lock")).unwrap();
    assert!(
        lock.contains("repo ="),
        "extra still needs the pin:\n{lock}"
    );
    assert!(
        clone.join("keep.txt").exists(),
        "the shared clone was removed"
    );

    let (code, out) = run_in(&extra, &["remove", "repo"]);
    assert_eq!(code, 0, "{out}");
    assert!(!clone.exists(), "the last declaration frees the clone");
    let lock = fs::read_to_string(root.join("Lagom.lock")).unwrap();
    assert!(!lock.contains("repo ="), "{lock}");

    let _ = fs::remove_dir_all(&root);
}

/// Audit reads pins from the workspace lock, not from a member-local one.
#[test]
fn audit_reads_the_shared_lock() {
    let root = base("audit");
    write_workspace(&root, &["app"]);
    let app = write_member(&root, "app");
    let sha = "0123456789abcdef0123456789abcdef01234567";
    fs::write(
        app.join("Lagom.toml"),
        format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nrepo = \"git+https://example.com/x\"\n"),
    )
    .unwrap();
    fs::write(
        root.join("Lagom.lock"),
        format!("repo = \"git+https://example.com/x@{sha}\"\n"),
    )
    .unwrap();

    let (code, out) = run_in(&app, &["audit"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no advisories"), "{out}");

    let _ = fs::remove_dir_all(&root);
}
