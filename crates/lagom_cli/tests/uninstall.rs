// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom uninstall` behavior, tested against the real binary with HOME redirected to a sandbox.
//! Plan-only default, `--yes` execution, refusals, rc cleanup, and the nothing-found report.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn fresh(tag: &str) -> Sandbox {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "lagom_uninst_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(&home).expect("sandbox home");
        Sandbox { root, home }
    }

    fn install_dir(&self, name: &str) -> PathBuf {
        let dir = self.home.join(name);
        fs::create_dir_all(dir.join("lib/lagom")).expect("install dir");
        fs::write(dir.join("lagom"), b"binary").expect("binary");
        fs::write(dir.join("lib/lagom/rustc.txt"), "stub").expect("stamp");
        dir
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let exe = env!("CARGO_BIN_EXE_lagom");
        let mut cmd = Command::new(exe);
        cmd.args(["uninstall"]).args(args);
        cmd.env("HOME", &self.home);
        cmd.env("USERPROFILE", &self.home); // Windows spelling of HOME
        let out = cmd.output().expect("run lagom uninstall");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .replace("\r\n", "\n");
        (out.status.code().unwrap_or(-1), text)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn plan_only_by_default() {
    let sb = Sandbox::fresh("plan");
    let dir = sb.install_dir("lagom");
    let (code, out) = sb.run(&[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("uninstall plan"), "{out}");
    assert!(out.contains("nothing was changed"), "{out}");
    assert!(dir.join("lagom").exists(), "plan-only must not delete");
    assert!(dir.join("lib/lagom").exists(), "plan-only must not delete");
}

#[test]
fn yes_removes_the_install_folder() {
    let sb = Sandbox::fresh("yes");
    let dir = sb.install_dir("lagom");
    let (code, out) = sb.run(&["--yes"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        !dir.exists(),
        "the install folder should be gone: {}",
        dir.display()
    );
    assert!(out.contains("removed"), "{out}");
    assert!(out.contains("lagom is uninstalled"), "{out}");
}

#[test]
fn nothing_found_reports_cleanly() {
    let sb = Sandbox::fresh("empty");
    let (code, out) = sb.run(&["--yes"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("nothing to uninstall"), "{out}");
}

#[test]
fn refuses_source_checkouts() {
    let sb = Sandbox::fresh("checkout");
    let dir = sb.install_dir("lagom");
    fs::write(dir.join("Cargo.toml"), b"[package]\nname = \"lagom\"\n").expect("manifest");
    let (code, out) = sb.run(&["--yes"]);
    assert_eq!(code, 0, "a refusal is a successful plan, not a crash: {out}");
    assert!(out.contains("refusing"), "{out}");
    assert!(out.contains("Cargo.toml"), "{out}");
    assert!(dir.exists(), "a checkout must not be deleted");
}

#[test]
fn refuses_cargo_target_dirs() {
    let sb = Sandbox::fresh("target");
    let dir = sb.install_dir("lagom");
    fs::create_dir_all(dir.join("incremental")).expect("marker");
    let (code, out) = sb.run(&["--yes"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("refusing"), "{out}");
    assert!(out.contains("target directory") || out.contains("cargo"), "{out}");
    assert!(dir.exists(), "a cargo target dir must not be deleted");
}

#[test]
fn rc_cleanup_removes_only_lagom_path_lines() {
    let sb = Sandbox::fresh("rc");
    let _dir = sb.install_dir("lagom");
    fs::write(
        sb.home.join(".zshrc"),
        "export EDITOR=helix\nexport PATH=\"$PATH:$HOME/lagom\"\nalias gs='git status'\n",
    )
    .expect("zshrc");
    fs::write(sb.home.join(".bashrc"), "export JAVA_HOME=/opt/java\n").expect("bashrc");

    let (code, out) = sb.run(&["--rc"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(".zshrc"), "{out}");
    let zshrc = fs::read_to_string(sb.home.join(".zshrc")).expect("read plan-time zshrc");
    assert!(zshrc.contains("lagom"), "plan-only must not rewrite");

    let (code, out) = sb.run(&["--rc", "--yes"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("PATH line(s) from"), "{out}");
    let zshrc = fs::read_to_string(sb.home.join(".zshrc")).expect("read zshrc");
    assert!(!zshrc.contains("lagom"), "the lagom PATH line must go: {zshrc}");
    assert!(zshrc.contains("EDITOR=helix"), "other lines must stay: {zshrc}");
    assert!(zshrc.contains("alias gs"), "other lines must stay: {zshrc}");
    let bashrc = fs::read_to_string(sb.home.join(".bashrc")).expect("read bashrc");
    assert_eq!(
        bashrc, "export JAVA_HOME=/opt/java\n",
        "an rc without a lagom line must not be touched"
    );
}

#[test]
fn usage_lists_uninstall() {
    let exe = env!("CARGO_BIN_EXE_lagom");
    let out = Command::new(exe).arg("--help").output().expect("help");
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    assert!(text.contains("uninstall"), "{text}");
}
