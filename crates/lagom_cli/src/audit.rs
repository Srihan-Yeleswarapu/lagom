// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom audit` (20.1, 28.4): check a project's pinned dependencies against a local advisory feed, and check that git dependencies are pinned at all.
//!
//! The feed is ordinary JSON, so a project can vendor it or generate it from any registry:
//!
//! ```json
//! [
//!   {"id": "LAGOM-2026-0001", "package": "cards",
//!    "affected": "<0.2.0", "summary": "Cards before 0.2.0 trust the suit name."}
//! ]
//! ```
//!
//! `affected` accepts `*`, an exact version, or `<`, `<=`, `>`, `>=` with a dotted numeric version.
//! A dependency whose version is a git commit matches only `*`: commit ranges need a commit-aware feed, which this build does not have.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::args::{CliError, CliResult};
use super::packages::{
    contains_unsafe, context, declares_unsafe, dependency_dir, is_git_source, read_dependencies,
    read_lock, resolve_with_lock, valid_package_name, version_triple, workspace_error, Dependency,
    LOCK, MANIFEST,
};

#[derive(Debug)]
struct Finding {
    package: String,
    version: Option<String>,
    detail: String,
}

fn package_version(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = line.strip_prefix("version") {
                let rest = rest.trim_start();
                let value = rest.strip_prefix('=').map(str::trim).unwrap_or(rest);
                return Some(value.trim_matches('"').trim().to_string());
            }
        }
    }
    None
}

fn version_matches(affected: &str, version: Option<&str>) -> bool {
    let affected = affected.trim();
    if affected == "*" {
        return true;
    }
    let Some(version) = version else {
        return false;
    };
    let Some(v) = version_triple(version) else {
        // A commit hash can only be compared for equality.
        return affected == version;
    };
    for (op, rest) in [
        ("<=", affected.strip_prefix("<=")),
        (">=", affected.strip_prefix(">=")),
        ("<", affected.strip_prefix('<')),
        (">", affected.strip_prefix('>')),
    ] {
        if let Some(rest) = rest {
            let Some(bound) = version_triple(rest) else {
                return false;
            };
            return match op {
                "<=" => v <= bound,
                ">=" => v >= bound,
                "<" => v < bound,
                ">" => v > bound,
                _ => false,
            };
        }
    }
    version_triple(affected) == Some(v)
}

fn is_git(source: &str) -> bool {
    is_git_source(source)
}

fn pinned_commit(source: &str) -> Option<&str> {
    let (_, sha) = source.rsplit_once('@')?;
    let sha = sha.trim();
    if sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(sha)
    } else {
        None
    }
}

/// The dependency's version for advisory matching: the manifest version for a registry dependency, the dependency manifest's `[package] version` for a path, and none for a git source (its resolved SHA is not a semver).
fn dep_version(package: &Path, dep: &Dependency) -> Option<String> {
    if is_git(&dep.source) {
        return None;
    }
    let path = PathBuf::from(&dep.source);
    if path.is_dir() {
        return package_version(&package.join(path));
    }
    if version_triple(&dep.source).is_some() {
        return Some(dep.source.clone());
    }
    None
}

fn read_feed(path: &Path) -> Result<Vec<Value>, CliError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| CliError::Message(format!("reading advisories {}: {e}", path.display())))?;
    let parsed: Value = serde_json::from_str(&text).map_err(|e| {
        CliError::Message(format!("advisories {} is not JSON: {e}", path.display()))
    })?;
    let list = if let Some(list) = parsed.as_array() {
        list.clone()
    } else if let Some(list) = parsed.get("advisories").and_then(|v| v.as_array()) {
        list.clone()
    } else {
        return Err(CliError::Message(format!(
            "advisories {} must be a JSON array (or an object with an `advisories` array).",
            path.display()
        )));
    };
    Ok(list)
}

fn collect_findings(
    package: &Path,
    root: &Path,
    deps: &[Dependency],
    feed: Option<&[Value]>,
) -> Vec<Finding> {
    // The lock and the vendors are shared by the workspace root; the dependencies and their path sources belong to the package.
    let lock = read_lock(root);
    let mut findings = Vec::new();
    for dep in deps {
        if !valid_package_name(&dep.name) {
            findings.push(Finding {
                package: dep.name.clone(),
                version: None,
                detail: "is not a valid package name (letters, digits, `_`, `-` only)".to_string(),
            });
            continue;
        }
        // The lock's resolved version is what the build uses.
        let resolved = resolve_with_lock(dep, &lock);
        let version = dep_version(package, &resolved);
        // 28.3: a dependency that uses `unsafe` must say so in its manifest.
        // Resolve the same way the build does: git clones, path deps in place, and registry packs under `.lagom/<name>-<version>/`.
        if let Some(package_dir) = dependency_dir(package, root, &resolved) {
            if contains_unsafe(&package_dir) && !declares_unsafe(&package_dir) {
                findings.push(Finding {
                    package: dep.name.clone(),
                    version: version.clone(),
                    detail: format!(
                        "uses `unsafe` but does not declare `contains unsafe = true` in its {MANIFEST}"
                    ),
                });
            }
        }
        if is_git(&dep.source) {
            let pinned = lock
                .iter()
                .find(|l| l.name == dep.name)
                .and_then(|l| pinned_commit(&l.source))
                .is_some();
            if !pinned {
                findings.push(Finding {
                    package: dep.name.clone(),
                    version: None,
                    detail: format!(
                        "git dependency is not pinned in {LOCK}; a build would follow a moving ref"
                    ),
                });
            }
        }
        if let Some(feed) = feed {
            for advisory in feed {
                let Some(package) = advisory.get("package").and_then(|v| v.as_str()) else {
                    continue;
                };
                if package != dep.name {
                    continue;
                }
                let affected = advisory
                    .get("affected")
                    .and_then(|v| v.as_str())
                    .unwrap_or("*");
                if !version_matches(affected, version.as_deref()) {
                    continue;
                }
                let id = advisory
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(no id)");
                let summary = advisory
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no summary");
                findings.push(Finding {
                    package: dep.name.clone(),
                    version: version.clone(),
                    detail: format!("{id}: {summary}"),
                });
            }
        }
    }
    findings
}

pub fn cmd_audit(rest: &[String]) -> CliResult {
    let mut advisories: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--advisories" => {
                i += 1;
                advisories = Some(PathBuf::from(rest.get(i).cloned().ok_or_else(|| {
                    CliError::Message("`--advisories` needs a file after it.".to_string())
                })?));
            }
            "--help" | "-h" => {
                println!(
                    "lagom audit [--advisories FILE]\n\n\
                     Check the project's dependencies in Lagom.toml/Lagom.lock\n\
                     against a local advisory feed, and report git dependencies\n\
                     that are not pinned. The feed is a JSON array:\n\n\
                     [{{\"id\": \"LAGOM-2026-0001\", \"package\": \"cards\",\n                      \"affected\": \"<0.2.0\", \"summary\": \"…\"}}]\n\n\
                     `affected` accepts *, an exact version, or <, <=, >, >=."
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown audit flag `{other}` (try `lagom audit --help`)."
                )));
            }
            other => {
                return Err(CliError::Message(format!(
                    "`lagom audit` works from the project directory and takes no file argument (`{other}`)."
                )));
            }
        }
        i += 1;
    }

    let ctx = context(Path::new("."));
    if ctx.is_virtual_workspace() {
        return Err(workspace_error(&ctx));
    }
    let dir = &ctx.package;
    if !dir.join(MANIFEST).exists() {
        return Err(CliError::Message(format!(
            "no {MANIFEST} here — run `lagom audit` from a project directory (create one with `lagom new`)."
        )));
    }
    let deps = read_dependencies(dir);
    if deps.is_empty() {
        println!("no dependencies in {MANIFEST} — nothing to audit.");
        return Ok(());
    }
    let feed = match advisories {
        Some(path) => Some(read_feed(&path)?),
        None => None,
    };
    println!(
        "auditing {} dependenc{} in {}{}",
        deps.len(),
        if deps.len() == 1 { "y" } else { "ies" },
        std::fs::canonicalize(dir)
            .unwrap_or_else(|_| dir.to_path_buf())
            .display(),
        if feed.is_some() {
            ""
        } else {
            " (no advisory feed given; checking pins only)"
        }
    );

    let findings = collect_findings(dir, &ctx.root, &deps, feed.as_deref());
    for f in &findings {
        match &f.version {
            Some(v) => println!("  {} {v} — {}", f.package, f.detail),
            None => println!("  {} — {}", f.package, f.detail),
        }
    }
    if findings.is_empty() {
        println!("no advisories, unpinned git dependencies, or undeclared unsafe code found.");
        Ok(())
    } else {
        println!(
            "\n{} finding{} — audit failed.",
            findings.len(),
            if findings.len() == 1 { "" } else { "s" }
        );
        Err(CliError::Exit(1))
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn tmpdir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_audit_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn msg(e: CliError) -> String {
        match e {
            CliError::Message(m) | CliError::Compile(m) | CliError::Tool(m) => m,
            CliError::Exit(c) => format!("exit {c}"),
        }
    }

    #[test]
    fn version_matches_star_exact_and_ordered_bounds() {
        assert!(version_matches("*", None));
        assert!(version_matches("*", Some("0.1.0")));
        assert!(version_matches("0.1.0", Some("0.1.0")));
        assert!(!version_matches("0.1.0", Some("0.1.1")));
        assert!(version_matches("<0.2.0", Some("0.1.9")));
        assert!(!version_matches("<0.2.0", Some("0.2.0")));
        assert!(version_matches("<=0.2.0", Some("0.2.0")));
        assert!(!version_matches("<=0.2.0", Some("0.2.1")));
        assert!(version_matches(">0.1.0", Some("0.2.0")));
        assert!(!version_matches(">0.2.0", Some("0.2.0")));
        assert!(version_matches(">=0.2.0", Some("0.2.0")));
        assert!(!version_matches(">=0.3.0", Some("0.2.9")));
        assert!(version_matches("  <0.2.0  ", Some("0.1.0")));
    }

    #[test]
    fn version_matches_handles_commits_missing_versions_and_bad_bounds() {
        assert!(!version_matches("0.1.0", None));
        assert!(!version_matches("<0.2.0", None));
        assert!(version_matches("abc1234", Some("abc1234")));
        assert!(!version_matches("abc1234", Some("def5678")));
        assert!(!version_matches("<not-a-version", Some("0.1.0")));
        assert!(!version_matches("0.2.0-rc1", Some("0.1.0")));
        assert!(!version_matches("", Some("0.1.0")));
    }

    #[test]
    fn pinned_commit_accepts_hex_pins_of_at_least_seven_chars() {
        assert_eq!(pinned_commit("git+https://host/r@abcdef0"), Some("abcdef0"));
        assert_eq!(pinned_commit("git+https://host/r@ABCDEF12"), Some("ABCDEF12"));
        assert_eq!(pinned_commit("git+https://host/r@abcdef"), None);
        assert_eq!(pinned_commit("git+https://host/r@xyz1234"), None);
        assert_eq!(pinned_commit("git+https://host/r"), None);
        assert_eq!(pinned_commit("0.1.0@sha256:abcdef0"), None);
        assert_eq!(pinned_commit("@abcdef0"), Some("abcdef0"));
    }

    #[test]
    fn package_version_reads_only_the_package_table() {
        let dir = tmpdir("pkgver");
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"cards\"\nversion = \"0.2.0\"\n\n[dependencies]\nversion = \"9.9.9\"\n",
        )
        .unwrap();
        assert_eq!(package_version(&dir), Some("0.2.0".into()));
        std::fs::write(dir.join(MANIFEST), "[dependencies]\nversion = \"9.9.9\"\n").unwrap();
        assert_eq!(package_version(&dir), None);
        std::fs::write(dir.join(MANIFEST), "[package]\nname = \"cards\"\n").unwrap();
        assert_eq!(package_version(&dir), None);
        assert_eq!(package_version(&tmpdir("nomanifest")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dep_version_uses_manifest_path_version_or_registry_string() {
        let pkg = tmpdir("depver");
        let dep_dir = pkg.join("cards");
        std::fs::create_dir_all(&dep_dir).unwrap();
        std::fs::write(dep_dir.join(MANIFEST), "[package]\nversion = \"0.3.1\"\n").unwrap();
        assert_eq!(
            dep_version(
                &pkg,
                &Dependency { name: "cards".into(), source: dep_dir.to_str().unwrap().into() }
            ),
            Some("0.3.1".into())
        );
        assert_eq!(
            dep_version(&pkg, &Dependency { name: "math".into(), source: "1.2.3".into() }),
            Some("1.2.3".into())
        );
        assert_eq!(
            dep_version(&pkg, &Dependency { name: "git".into(), source: "git+https://host/r".into() }),
            None
        );
        assert_eq!(
            dep_version(&pkg, &Dependency { name: "weird".into(), source: "not-a-version".into() }),
            None
        );
        let _ = std::fs::remove_dir_all(&pkg);
    }

    #[test]
    fn read_feed_accepts_arrays_and_wrapped_lists_and_rejects_the_rest() {
        let dir = tmpdir("feed");
        let feed = dir.join("feed.json");
        std::fs::write(&feed, r#"[{"id":"A"}]"#).unwrap();
        assert_eq!(read_feed(&feed).unwrap().len(), 1);
        std::fs::write(&feed, r#"{"advisories":[{"id":"A"},{"id":"B"}]}"#).unwrap();
        assert_eq!(read_feed(&feed).unwrap().len(), 2);
        std::fs::write(&feed, "not json").unwrap();
        assert!(msg(read_feed(&feed).unwrap_err()).contains("is not JSON"));
        std::fs::write(&feed, r#"{"other":[]}"#).unwrap();
        assert!(msg(read_feed(&feed).unwrap_err()).contains("must be a JSON array"));
        std::fs::write(&feed, r#"{"advisories": {}}"#).unwrap();
        assert!(msg(read_feed(&feed).unwrap_err()).contains("must be a JSON array"));
        let missing = read_feed(&dir.join("missing.json")).unwrap_err();
        assert!(msg(missing).contains("reading advisories"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_findings_reports_invalid_names_and_unpinned_git() {
        let root = tmpdir("findings1");
        let deps = vec![
            Dependency { name: "bad name".into(), source: "1.0.0".into() },
            Dependency { name: "cards".into(), source: "git+https://host/r".into() },
        ];
        let findings = collect_findings(&root, &root, &deps, None);
        assert!(findings.iter().any(|f| f.package == "bad name" && f.detail.contains("not a valid package name")));
        assert!(findings.iter().any(|f| f.package == "cards" && f.detail.contains("not pinned")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_findings_accepts_pinned_git_and_reports_unpinned_relative_to_lock() {
        let root = tmpdir("findings2");
        std::fs::write(
            root.join(LOCK),
            "cards = \"git+https://host/r@abcdef123456\"\n",
        )
        .unwrap();
        let deps = vec![Dependency { name: "cards".into(), source: "git+https://host/r".into() }];
        assert!(collect_findings(&root, &root, &deps, None).is_empty());
        let missing_lock = tmpdir("findings2b");
        assert!(!collect_findings(&missing_lock, &missing_lock, &deps, None).is_empty());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&missing_lock);
    }

    #[test]
    fn collect_findings_matches_advisories_with_defaults_and_version_filters() {
        let root = tmpdir("findings3");
        let deps = vec![Dependency { name: "cards".into(), source: "0.1.0".into() }];
        let feed = vec![
            serde_json::json!({"id": "LAGOM-1", "package": "cards", "affected": "<0.2.0", "summary": "bad deck"}),
            serde_json::json!({"id": "LAGOM-2", "package": "cards", "affected": ">=0.2.0", "summary": "not affected"}),
            serde_json::json!({"package": "other", "affected": "*", "summary": "other package"}),
            serde_json::json!({"package": "cards"}),
        ];
        let findings = collect_findings(&root, &root, &deps, Some(&feed));
        assert!(findings.iter().any(|f| f.detail.contains("LAGOM-1: bad deck")));
        assert!(!findings.iter().any(|f| f.detail.contains("LAGOM-2")));
        assert!(!findings.iter().any(|f| f.detail.contains("other package")));
        assert!(findings.iter().any(|f| f.detail.contains("(no id): no summary")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_findings_requires_declared_unsafe_for_dependencies() {
        let root = tmpdir("findings4");
        let dep = root.join("risky");
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(dep.join("lib.lagom"), "unsafe because raw call\n    say 1\n").unwrap();
        std::fs::write(dep.join(MANIFEST), "[package]\nname = \"risky\"\nversion = \"0.1.0\"\n").unwrap();
        let deps = vec![Dependency { name: "risky".into(), source: "risky".into() }];
        let findings = collect_findings(&root, &root, &deps, None);
        assert!(findings.iter().any(|f| f.detail.contains("uses `unsafe` but does not declare")));
        std::fs::write(
            dep.join(MANIFEST),
            "[package]\nname = \"risky\"\nversion = \"0.1.0\"\ncontains unsafe = true\n",
        )
        .unwrap();
        assert!(collect_findings(&root, &root, &deps, None).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cmd_audit_parse_errors_and_help_are_clean() {
        assert!(cmd_audit(&["--help".to_string()]).is_ok());
        assert!(cmd_audit(&["-h".to_string()]).is_ok());
        match cmd_audit(&["--advisories".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("needs a file"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_audit(&["--bogus".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("unknown audit flag"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_audit(&["extra".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("takes no file argument"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn is_git_mirrors_the_package_classifier() {
        assert!(is_git("git+https://host/r"));
        assert!(is_git("https://host/r.git"));
        assert!(!is_git("0.1.0"));
        assert!(!is_git("cards"));
    }
}
