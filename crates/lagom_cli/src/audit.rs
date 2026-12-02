// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom audit` (20.1, 28.4): check a project's pinned dependencies against
//! a local advisory feed, and check that git dependencies are pinned at all.
//!
//! The feed is ordinary JSON, so a project can vendor it or generate it from
//! any registry:
//!
//! ```json
//! [
//!   {"id": "LAGOM-2026-0001", "package": "cards",
//!    "affected": "<0.2.0", "summary": "Cards before 0.2.0 trust the suit name."}
//! ]
//! ```
//!
//! `affected` accepts `*`, an exact version, or `<`, `<=`, `>`, `>=` with a
//! dotted numeric version. A dependency whose version is a git commit matches
//! only `*`: commit ranges need a commit-aware feed, which this build does not
//! pretend to have.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::args::{CliError, CliResult};
use super::packages::{
    contains_unsafe, context, declares_unsafe, dependency_dir, read_dependencies, read_lock,
    resolve_with_lock, valid_package_name, workspace_error, Dependency, LOCK, MANIFEST,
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

fn version_triple(text: &str) -> Option<[u64; 3]> {
    let core = text.split(['-', '+']).next()?.trim();
    let mut out = [0u64; 3];
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out[i] = part.parse().ok()?;
    }
    Some(out)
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
        // A commit hash: equality is the only honest comparison.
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
    source.starts_with("git+")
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

/// The dependency's version for advisory matching: the manifest version for a
/// registry dependency, the dependency manifest's `[package] version` for a
/// path, and none for a git source (its resolved SHA is not a semver).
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
    // The lock and the vendors are shared by the workspace root; the
    // dependencies and their path sources belong to the package.
    let lock = read_lock(root);
    let mut findings = Vec::new();
    for dep in deps {
        if !valid_package_name(&dep.name) {
            findings.push(Finding {
                package: dep.name.clone(),
                version: None,
                detail:
                    "is not a valid package name (one path component, no separators or leading dot)"
                        .to_string(),
            });
            continue;
        }
        // The lock's resolved version is what the build uses.
        let resolved = resolve_with_lock(dep, &lock);
        let version = dep_version(package, &resolved);
        // 28.3: a dependency that uses `unsafe` must say so in its manifest.
        // Resolve the same way the build does: git clones, path deps in
        // place, and registry packs under `.lagom/<name>-<version>/`.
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
