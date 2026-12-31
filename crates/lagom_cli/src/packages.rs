// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Package workflow (20.2): dependencies in `Lagom.toml`, pins in `Lagom.lock`, and the vendored merge for build/run.
//! `.lagom/` is machine-local and regenerated from the lock; no network at build time.

use std::path::{Path, PathBuf};

use super::args::{read_source, CliError, CliResult};

pub const MANIFEST: &str = "Lagom.toml";
pub const LOCK: &str = "Lagom.lock";
pub const VENDOR_DIR: &str = ".lagom";

/// Package name: letters, digits, `_`, `-`; strict because it becomes a path and TOML key.
pub fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !name.starts_with('-')
}

/// Workspace member path: relative, no `.`/`..`/empty components.
fn valid_member_path(member: &str) -> bool {
    !member.is_empty()
        && !member.starts_with('/')
        && !member.starts_with('\\')
        // Windows drive prefix, even on Unix.
        && !(member.len() >= 2
            && member.as_bytes()[0].is_ascii_alphabetic()
            && member.as_bytes()[1] == b':')
        && member
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Registry pin: `0.1.0` or `0.1.0@sha256:<hex>`; git pins have a different prefix.
pub(crate) fn registry_pin(source: &str) -> Option<(String, Option<String>)> {
    let (version, hash) = match source.split_once("@sha256:") {
        Some((version, hash)) => (version, Some(format!("sha256:{hash}"))),
        None => (source, None),
    };
    looks_like_version(version).then(|| (version.to_string(), hash))
}

/// Where one package operation reads and writes.
/// `package` owns the manifest and sources; `root` owns `Lagom.lock` and `.lagom/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub package: PathBuf,
    pub root: PathBuf,
}

impl Context {
    pub fn vendor(&self) -> PathBuf {
        self.root.join(VENDOR_DIR)
    }

    /// Virtual workspace root: a `[workspace]` with no `[package]` of its own.
    pub fn is_virtual_workspace(&self) -> bool {
        self.package == self.root
            && workspace_members(&self.root).is_some()
            && !declares_package(&self.root)
    }
}

/// Resolve the package context: nearest workspace root above `start`, else `start` is the root.
pub fn context(start: &Path) -> Context {
    // canonicalize so `package == root` works and member-relative sources stay stable.
    let absolute = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(start))
            .unwrap_or_else(|_| start.to_path_buf())
    };
    let root = workspace_root(&absolute).unwrap_or_else(|| absolute.clone());
    Context {
        package: absolute,
        root,
    }
}

pub fn workspace_root(start: &Path) -> Option<PathBuf> {
    let absolute = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    let mut dir = absolute.as_path();
    loop {
        if workspace_members(dir).is_some() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

/// The `members = [...]` list of a workspace manifest, or `None` if it is not a workspace.
pub fn workspace_members(root: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(root.join(MANIFEST)).ok()?;
    let mut saw_workspace = false;
    let mut in_workspace = false;
    let mut in_members = false;
    let mut members = Vec::new();
    for line in text.lines() {
        // strip trailing comment on a header line
        let line = strip_comment(line);
        if line.starts_with('[') {
            in_workspace = line == "[workspace]";
            saw_workspace |= in_workspace;
            in_members = false;
            continue;
        }
        if !in_workspace {
            continue;
        }
        let rest = if in_members {
            line
        } else {
            let Some(rest) = line.strip_prefix("members") else {
                continue;
            };
            let rest = rest.trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            in_members = true;
            rest
        };
        members.extend(quoted_names(rest));
        if rest.contains(']') {
            in_members = false;
        }
    }
    saw_workspace.then_some(members)
}

fn quoted_names(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('"') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else {
            break;
        };
        let name = after[..close].trim();
        if !name.is_empty() {
            out.push(name.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

fn declares_package(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(MANIFEST)) else {
        return false;
    };
    text.lines()
        .any(|line| line.split('#').next().unwrap_or("").trim() == "[package]")
}

/// Package dirs covered by the shared lock: declared members, then the package itself.
fn lock_packages(ctx: &Context) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = workspace_members(&ctx.root)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| valid_member_path(m))
        .map(|m| ctx.root.join(m))
        .filter(|d| d.is_dir())
        .collect();
    if !dirs.iter().any(|d| d == &ctx.package) {
        dirs.push(ctx.package.clone());
    }
    dirs
}

fn push_dependency(out: &mut Vec<Dependency>, dep: Dependency) -> Result<(), CliError> {
    if !valid_package_name(&dep.name) {
        return Err(CliError::Message(format!(
            "`{}` is not a valid package name — use letters, digits, `_` or `-`.\n\
             Fix the [dependencies] table in {MANIFEST}.",
            dep.name
        )));
    }
    match out.iter().position(|d| d.name == dep.name) {
        Some(pos) if out[pos].source != dep.source => Err(CliError::Message(format!(
            "two workspace packages declare `{}` with different sources:\n  {}\n  {}\n\
             A shared lock pins one source per name; rename one dependency or make the sources identical.",
            dep.name, out[pos].source, dep.source
        ))),
        Some(_) => Ok(()),
        None => {
            out.push(dep);
            Ok(())
        }
    }
}

/// Union of the members' `[dependencies]` tables; one source per name, conflicts are errors.
/// `replace` is the row about to be written, checked against every member first.
fn collect_dependencies(
    ctx: &Context,
    replace: Option<&Dependency>,
) -> Result<Vec<Dependency>, CliError> {
    let mut out: Vec<Dependency> = Vec::new();
    for dir in lock_packages(ctx) {
        for dep in read_dependencies(&dir) {
            if dir == ctx.package && replace.map(|new| new.name == dep.name).unwrap_or(false) {
                continue;
            }
            push_dependency(&mut out, dep)?;
        }
    }
    if let Some(new) = replace {
        push_dependency(&mut out, new.clone())?;
    }
    Ok(out)
}

fn all_dependencies(ctx: &Context) -> Result<Vec<Dependency>, CliError> {
    collect_dependencies(ctx, None)
}

fn another_package_declares(ctx: &Context, name: &str) -> bool {
    lock_packages(ctx)
        .into_iter()
        .filter(|dir| dir != &ctx.package)
        .any(|dir| read_dependencies(&dir).iter().any(|d| d.name == name))
}

pub fn workspace_error(ctx: &Context) -> CliError {
    let members = workspace_members(&ctx.root).unwrap_or_default();
    let body = if members.is_empty() {
        "  (no members declared yet — add `members = [\"name\"]` under [workspace])".to_string()
    } else {
        members
            .iter()
            .map(|m| format!("  cd {m} && lagom <command>"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    CliError::Message(format!(
        "this is a workspace root, not a package — there is no program here to build.\n\
         Run the command from a member:\n{body}"
    ))
}

/// Source to compile: a package merges deps ahead of the entry file; a bare file compiles alone.
pub fn project_source(path: &Path, explicit: bool) -> Result<String, CliError> {
    let own = read_source(path)?;
    if explicit || !Path::new(MANIFEST).exists() {
        return Ok(own);
    }
    let ctx = context(Path::new("."));
    if ctx.is_virtual_workspace() {
        return Err(workspace_error(&ctx));
    }
    ensure_vendored(&ctx)?;
    match merged_sources(&ctx) {
        Some((merged, files)) if !files.is_empty() => Ok(merged),
        _ => Ok(own),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    pub name: String,
    pub source: String,
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quote => escaped = true,
            '"' => in_quote = !in_quote,
            '#' if !in_quote => return line[..i].trim(),
            _ => {}
        }
    }
    line.trim()
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    let v = v
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(v);
    let mut out = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub fn read_dependencies(dir: &Path) -> Vec<Dependency> {
    let Ok(text) = std::fs::read_to_string(dir.join(MANIFEST)) else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    let mut in_deps = false;
    for line in text.lines() {
        let line = strip_comment(line);
        if line == "[dependencies]" {
            in_deps = true;
            continue;
        }
        if line.starts_with('[') {
            in_deps = false;
            continue;
        }
        if in_deps {
            if let Some((name, source)) = line.split_once('=') {
                deps.push(Dependency {
                    name: name.trim().to_string(),
                    source: unquote(source),
                });
            }
        }
    }
    deps
}

/// Whether `source` names a git dependency (`git+`, https, ssh, `git@`, `file://`, `*.git`).
pub fn is_git_source(source: &str) -> bool {
    source.starts_with("git+") || is_git_url(source)
}

fn is_git_url(source: &str) -> bool {
    ["http://", "https://", "ssh://", "git@", "file://"]
        .iter()
        .any(|p| source.starts_with(p))
        || (source.ends_with(".git") && !looks_like_version(source))
}

/// `owner/repo` names the GitHub project when nothing on disk has that name.
pub fn github_shorthand(source: &str) -> Option<String> {
    if source.contains("://") || source.starts_with("git@") {
        return None;
    }
    let (owner, repo) = source.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    if Path::new(source).exists() {
        return None; // it is a path dependency, not a name
    }
    if owner.chars().chain(repo.chars()).any(|c| c.is_whitespace()) {
        return None;
    }
    Some(format!("https://github.com/{source}"))
}

pub fn looks_like_version(source: &str) -> bool {
    let parts: Vec<&str> = source.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

pub(crate) fn version_triple(text: &str) -> Option<[u64; 3]> {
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

pub fn git_capture(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git").args(args).output();
    match out {
        Err(e) => Err(format!("{e}")),
        Ok(out) if out.status.success() => {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// Shallow-clone `url` into `dest`, replacing any previous copy.
fn clone_into(package: &str, url: &str, dest: &Path) -> Result<(), CliError> {
    let _ = std::fs::remove_dir_all(dest);
    let dest_str = dest.to_str().unwrap_or_default();
    git_capture(&["clone", "--depth", "1", "--quiet", url, dest_str]).map_err(|git_err| {
        CliError::Message(format!(
            "could not fetch {package} from {url}: {git_err}\n\nCheck the URL and your network. The dependency was not recorded."
        ))
    })?;
    Ok(())
}

fn vendored_sha(dest: &Path) -> Result<String, String> {
    let dest_str = dest.to_str().unwrap_or_default();
    git_capture(&["-C", dest_str, "rev-parse", "HEAD"])
}

fn dep(name: &str, source: &str) -> Dependency {
    Dependency {
        name: name.to_string(),
        source: source.to_string(),
    }
}

/// Validate and add one dependency, updating the manifest and lock.
pub fn cmd_add(rest: &[String]) -> CliResult {
    if let Some(flag) = rest.iter().find(|a| a.starts_with('-')) {
        return Err(CliError::Message(format!(
            "`lagom add` takes no flags — `{flag}` would be recorded as a dependency named `{flag}`, which no build could ever vendor.\n\
             Command-level flags belong before the command: try `lagom --help` (or `lagom help`).\n\
             To record a dependency: `lagom add <name> <path|version>`."
        )));
    }
    let Some(name_arg) = rest.first() else {
        return Err(CliError::Message(
            "usage: lagom add <package> <path | git+<url> | owner/repo | version>".into(),
        ));
    };
    if rest.len() > 2 {
        return Err(CliError::Message(format!(
            "too many arguments: `lagom add` records one dependency as `<name> <path|version>` — got {}.\n\
             Add the dependencies one at a time.",
            rest.len()
        )));
    }
    let ctx = context(Path::new("."));
    if ctx.is_virtual_workspace() {
        return Err(workspace_error(&ctx));
    }
    // one-arg path form: the directory's manifest names the dependency
    let (name, requested) = if rest.len() == 1 && Path::new(name_arg).is_dir() {
        let dir = Path::new(name_arg);
        let pkg = manifest_name(dir).ok_or_else(|| missing_manifest(dir))?;
        (pkg, name_arg.clone())
    } else {
        let name = name_arg.clone();
        let requested = rest.get(1).cloned().unwrap_or_else(|| "0.1.0".to_string());
        // on-disk sources must be package dirs; git and GitHub sources are not paths
        let dir = Path::new(&requested);
        if dir.exists() {
            if !dir.is_dir() {
                return Err(CliError::Message(format!(
                    "`{}` is a file, not a package directory — a path dependency vendors a directory of `.lagom` sources.\n\
                     Pass the directory that holds them: `lagom add {name} <dir>`.",
                    requested
                )));
            }
            manifest_name(dir).ok_or_else(|| missing_manifest(dir))?;
        } else {
            // a path-looking source beats `owner/repo` shorthand
            let path_like = requested.starts_with('.')
                || requested.starts_with('/')
                || requested.contains('\\')
                || (requested.contains('/') && github_shorthand(&requested).is_none());
            if path_like && !is_git_source(&requested) {
                return Err(CliError::Message(format!(
                    "no such directory: `{requested}` — a path dependency must name a directory that exists, or every build would merge from nothing.\n\
                     If `{name}` is a registry package, record its version instead: `lagom add {name} 0.1.0`."
                )));
            }
        }
        (name, requested)
    };
    if !valid_package_name(&name) {
        return Err(CliError::Message(format!(
            "`{name}` is not a valid package name — use letters, digits, `_` or `-`.\n\
             Pick a name the vendor directory and manifest can hold: `lagom add <name> <path|version>`."
        )));
    }
    // preflight the new row against every member before writing
    let manifest_source = if is_git_source(&requested) {
        if requested.starts_with("git+") {
            requested.clone()
        } else {
            format!("git+{requested}")
        }
    } else if Path::new(&requested).exists() {
        requested.clone()
    } else if let Some(url) = github_shorthand(&requested) {
        format!("git+{url}")
    } else {
        requested.clone()
    };
    collect_dependencies(&ctx, Some(&dep(&name, &manifest_source)))?;
    upsert_manifest(&ctx.package)?;

    if is_git_source(&requested) {
        let pinned = add_git(&ctx, &name, &requested)?;
        refresh_lock(&ctx, &name, Some(pinned))?;
    } else if Path::new(&requested).exists() {
        _ = record(&ctx.package, &name, &requested)?;
        println!("added {name} ({requested}) to {MANIFEST}");
        report_unsafe_visibility(&name, Path::new(&requested));
        refresh_lock(&ctx, &name, Some(dep(&name, &requested)))?;
    } else if let Some(url) = github_shorthand(&requested) {
        println!("(no `{requested}` directory here — treating it as the GitHub package {url})");
        let pinned = add_git(&ctx, &name, &format!("git+{url}"))?;
        refresh_lock(&ctx, &name, Some(pinned))?;
    } else {
        // registry version: fetch and verify first; with no registry, record it for a later build
        if !looks_like_version(&requested) {
            return Err(CliError::Message(format!(
                "`{requested}` is not a registry version — use dotted numbers (for example 0.1.0).\n\
                 Prerelease and build-metadata suffixes are not supported yet."
            )));
        }
        let fetched = fetch_registry_pack(&ctx, &name, &requested, None)?;
        let pinned_source = match &fetched {
            Some(fetched) => format!("{requested}@{}", fetched.hash),
            None => requested.clone(),
        };
        _ = record(&ctx.package, &name, &requested)?;
        println!("added {name} ({requested}) to {MANIFEST}");
        if let Some(fetched) = &fetched {
            if fetched.copied {
                println!("vendored {name} {requested} from the local registry into {VENDOR_DIR}/{name}-{requested}");
            }
            report_unsafe_visibility(&name, &ctx.vendor().join(format!("{name}-{requested}")));
        }
        refresh_lock(&ctx, &name, Some(dep(&name, &pinned_source)))?;
    }
    Ok(())
}

/// 28.3: warn when a package uses `unsafe` without declaring it.
fn report_unsafe_visibility(name: &str, dir: &Path) {
    if !contains_unsafe(dir) {
        return;
    }
    if declares_unsafe(dir) {
        println!("note: {name} declares `contains unsafe = true`.");
    } else {
        eprintln!(
            "warning: {name} uses `unsafe` but does not declare `contains unsafe = true` under [package] in its {MANIFEST}; `lagom audit` will report it."
        );
    }
}

/// Clone, verify, record the unpinned URL in the manifest, and pin the commit in the lock.
fn add_git(ctx: &Context, name: &str, requested: &str) -> Result<Dependency, CliError> {
    let url = requested.strip_prefix("git+").unwrap_or(requested);
    let dest = ctx.vendor().join(name);
    clone_into(name, url, &dest)?;
    let sources = list_lagom(&dest);
    if sources.is_empty() {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(CliError::Message(format!(
            "cloned {url} but it contains no .lagom sources — that is not a Lagom package.\nThe empty clone was removed; the dependency was not recorded."
        )));
    }
    let sha = vendored_sha(&dest).map_err(|e| {
        CliError::Message(format!(
            "could not resolve the fetched commit for {name}: {e}"
        ))
    })?;
    let short: String = sha.chars().take(12).collect();

    // manifest: unpinned URL; lock: resolved commit
    let manifest_entry = dep(name, &format!("git+{url}"));
    _ = record(&ctx.package, name, &manifest_entry.source)?;
    println!(
        "added {name} ({url}) — {} .lagom source(s) vendored in {VENDOR_DIR}/{name}, pinned to {short} in {LOCK}",
        sources.len()
    );
    report_unsafe_visibility(name, &dest);
    Ok(dep(name, &format!("{}@{sha}", manifest_entry.source)))
}

fn record(dir: &Path, name: &str, source: &str) -> Result<Vec<Dependency>, CliError> {
    let mut deps = read_dependencies(dir);
    deps.retain(|d| d.name != name);
    deps.push(dep(name, source));
    write_dependencies(dir, &deps)?;
    Ok(read_dependencies(dir))
}

/// Rebuild the shared lock in manifest order, replacing `name` with `entry` (or dropping it).
fn refresh_lock(
    ctx: &Context,
    name: &str,
    entry: Option<Dependency>,
) -> Result<Vec<Dependency>, CliError> {
    let old = read_lock(&ctx.root);
    let keep_for_another = entry.is_none() && another_package_declares(ctx, name);
    let mut lock: Vec<Dependency> = Vec::new();
    for declared in all_dependencies(ctx)? {
        let chosen = if declared.name == name {
            match &entry {
                Some(pinned) => pinned.clone(),
                None if keep_for_another => old
                    .iter()
                    .find(|l| l.name == name)
                    .cloned()
                    .unwrap_or(declared),
                None => continue,
            }
        } else {
            old.iter()
                .find(|l| l.name == declared.name)
                .cloned()
                .unwrap_or(declared)
        };
        if !lock.iter().any(|l| l.name == chosen.name) {
            lock.push(chosen);
        }
    }
    lock.retain(|l| !l.name.is_empty());
    write_lock_in(&ctx.root, &lock)?;
    Ok(lock)
}

fn manifest_field(dir: &Path, field: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
    let mut in_pkg = false;
    for line in text.lines() {
        let line = strip_comment(line);
        if line == "[package]" {
            in_pkg = true;
            continue;
        }
        if line.starts_with('[') {
            in_pkg = false;
            continue;
        }
        if in_pkg {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == field {
                    let value = unquote(value);
                    if !value.is_empty() {
                        return Some(value);
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn manifest_name(dir: &Path) -> Option<String> {
    manifest_field(dir, "name")
}

pub(crate) fn manifest_version(dir: &Path) -> Option<String> {
    manifest_field(dir, "version")
}

/// Fetch a registry pack into the vendor dir; `expected` must match the index hash.
fn fetch_registry_pack(
    ctx: &Context,
    name: &str,
    version: &str,
    expected: Option<&str>,
) -> Result<Option<super::registry::Fetched>, CliError> {
    super::registry::fetch_pack(ctx, name, version, expected).map_err(CliError::Message)
}

pub(crate) fn resolve_with_lock(dep: &Dependency, lock: &[Dependency]) -> Dependency {
    if is_git_source(&dep.source) || !looks_like_version(&dep.source) {
        return dep.clone();
    }
    lock.iter()
        .find(|l| l.name == dep.name)
        .and_then(|l| registry_pin(&l.source))
        .map(|(version, _)| Dependency {
            name: dep.name.clone(),
            source: version,
        })
        .unwrap_or_else(|| dep.clone())
}

fn missing_manifest(dir: &Path) -> CliError {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "package".to_string());
    CliError::Message(format!(
        "`{}` has no {MANIFEST} manifest, so the package declares no name — vendoring it would merge sources under a key nobody declared.\n\
         Create the manifest in that directory first:\n\
         \n\
             [package]\n\
             name = \"{name}\"\n\
         \n\
             [dependencies]\n\
         \n\
         then re-run this command.",
        dir.display()
    ))
}

pub fn cmd_remove(rest: &[String]) -> CliResult {
    let Some(name) = rest.first() else {
        return Err(CliError::Message("usage: lagom remove <package>".into()));
    };
    if !valid_package_name(name) {
        return Err(CliError::Message(format!(
            "`{name}` is not a valid package name, so there is nothing safe to remove."
        )));
    }
    let ctx = context(Path::new("."));
    if ctx.is_virtual_workspace() {
        return Err(workspace_error(&ctx));
    }
    let deps = read_dependencies(&ctx.package);
    let removed = deps.iter().find(|d| d.name == *name).cloned();
    let mut remaining = deps;
    remaining.retain(|d| d.name != *name);
    let removed = match removed {
        Some(gone) => gone,
        None => return Err(CliError::Message(format!("`{name}` is not a dependency"))),
    };
    // keep the clone while another member still declares the dependency
    let shared = another_package_declares(&ctx, name);
    write_dependencies(&ctx.package, &remaining)?;
    refresh_lock(&ctx, name, None)?;
    if is_git_source(&removed.source) && !shared {
        let _ = std::fs::remove_dir_all(ctx.vendor().join(name));
    }
    println!("removed {name} from {MANIFEST}");
    Ok(())
}

fn upsert_manifest(dir: &Path) -> CliResult {
    let path = dir.join(MANIFEST);
    if path.exists() {
        return Ok(());
    }
    let name = std::env::current_dir()
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "project".to_string());
    std::fs::write(
        &path,
        format!("[package]\nname = {}\n\n[dependencies]\n", quote(&name)),
    )
    .map_err(|e| CliError::Message(format!("writing {MANIFEST}: {e}")))
}

fn write_dependencies(dir: &Path, deps: &[Dependency]) -> CliResult {
    let path = dir.join(MANIFEST);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|_| "[package]\nname = \"project\"\n".into());
    let mut out: Vec<String> = Vec::new();
    let mut written = false;
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = strip_comment(line);
        if trimmed == "[dependencies]" {
            in_deps = true;
            out.push(line.to_string());
            for d in deps {
                out.push(format!("{} = {}", d.name, quote(&d.source)));
            }
            written = true;
            continue;
        }
        // replace dep lines wholesale; consuming one line here used to duplicate keys on the second add
        if in_deps && trimmed.starts_with('[') {
            in_deps = false;
            out.push(line.to_string());
            continue;
        }
        if in_deps && (trimmed.is_empty() || trimmed.contains('=')) {
            continue;
        }
        out.push(line.to_string());
    }
    if !written {
        out.push("[dependencies]".to_string());
        for d in deps {
            out.push(format!("{} = \"{}\"", d.name, d.source));
        }
    }
    std::fs::write(path, out.join("\n") + "\n")
        .map_err(|e| CliError::Message(format!("writing {MANIFEST}: {e}")))
}

pub fn contains_unsafe(dir: &Path) -> bool {
    for file in list_lagom(dir) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let lexed = lagom_lexer::lex(&text);
        if lexed
            .items
            .iter()
            .any(|(item, _)| matches!(item, lagom_lexer::Item::Kw(lagom_lexer::Kw::Unsafe)))
        {
            return true;
        }
    }
    false
}

pub fn declares_unsafe(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(MANIFEST)) else {
        return false;
    };
    let mut in_package = false;
    for line in text.lines() {
        let line = strip_comment(line);
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package {
            let normalized: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if normalized.eq_ignore_ascii_case("contains unsafe = true") {
                return true;
            }
        }
    }
    false
}

pub fn read_lock(dir: &Path) -> Vec<Dependency> {
    let Ok(text) = std::fs::read_to_string(dir.join(LOCK)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let line = strip_comment(line);
            let (name, source) = line.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(dep(name, &unquote(source)))
        })
        .collect()
}

pub fn write_lock_in(dir: &Path, deps: &[Dependency]) -> CliResult {
    let mut lines =
        vec!["# Lagom.lock — resolved dependencies. Edit via `lagom add`/`remove`.".to_string()];
    let mut sorted: Vec<&Dependency> = deps.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    for d in sorted {
        lines.push(format!("{} = {}", d.name, quote(&d.source)));
    }
    std::fs::write(dir.join(LOCK), lines.join("\n") + "\n")
        .map_err(|e| CliError::Message(format!("writing {LOCK}: {e}")))
}

/// Dependency sources plus the package's own `.lagom` files, deps first.
/// Path deps resolve from the package; vendored deps from the root's `.lagom/`.
pub fn merged_sources(ctx: &Context) -> Option<(String, Vec<PathBuf>)> {
    let deps = read_dependencies(&ctx.package);
    let lock = read_lock(&ctx.root);
    let mut files: Vec<PathBuf> = Vec::new();
    let mut merged = String::new();
    for dep in &deps {
        let resolved = resolve_with_lock(dep, &lock);
        let Some(dir) = dependency_dir(&ctx.package, &ctx.root, &resolved) else {
            continue; // the build reports the missing dependency source
        };
        let mut sources: Vec<PathBuf> = list_lagom(&dir);
        sources.sort();
        for f in sources {
            if let Ok(text) = std::fs::read_to_string(&f) {
                merged.push_str(&text);
                merged.push('\n');
                files.push(f);
            }
        }
    }
    for f in list_lagom(&ctx.package) {
        if let Ok(text) = std::fs::read_to_string(&f) {
            merged.push_str(&text);
            merged.push('\n');
            files.push(f);
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some((merged, files))
    }
}

pub(crate) fn dependency_dir(package: &Path, root: &Path, dep: &Dependency) -> Option<PathBuf> {
    if !valid_package_name(&dep.name) {
        return None;
    }
    if is_git_source(&dep.source) {
        let vendored = root.join(VENDOR_DIR).join(&dep.name);
        return vendored.is_dir().then_some(vendored);
    }
    let plain = package.join(&dep.source);
    if plain.is_dir() {
        return Some(plain);
    }
    if looks_like_version(&dep.source) {
        let vendored = root
            .join(VENDOR_DIR)
            .join(format!("{}-{}", dep.name, dep.source));
        return vendored.is_dir().then_some(vendored);
    }
    None
}

/// Make sure dependencies are on disk and git deps sit at their lock pin; called before merging.
pub fn ensure_vendored(ctx: &Context) -> Result<(), CliError> {
    let deps = read_dependencies(&ctx.package);
    if deps.is_empty() {
        return Ok(());
    }
    let lock = read_lock(&ctx.root);
    let lock_git_pin = |dep_name: &str| {
        lock.iter()
            .find(|l| l.name == dep_name)
            .and_then(|l| l.source.rsplit_once('@'))
            .map(|(_, sha)| sha.to_string())
    };
    for dep in &deps {
        if !valid_package_name(&dep.name) {
            return Err(CliError::Message(format!(
                "`{}` is not a valid package name — use letters, digits, `_` or `-`.",
                dep.name
            )));
        }
        if is_git_source(&dep.source) {
            let dest = ctx.vendor().join(&dep.name);
            let pin = lock_git_pin(&dep.name);
            let vendored = dest.is_dir() && !list_lagom(&dest).is_empty();
            match (vendored, pin) {
                (true, None) => {}
                (true, Some(want)) => {
                    if vendored_sha(&dest).unwrap_or_default() != want {
                        refetch_at(dest.clone(), &dep.name, &dep.source, Some(&want))?;
                    }
                }
                (false, pin) => {
                    refetch_at(dest.clone(), &dep.name, &dep.source, pin.as_deref())?;
                }
            }
            continue;
        }
        if ctx.package.join(&dep.source).is_dir() {
            continue;
        }
        if !looks_like_version(&dep.source) {
            return Err(CliError::Message(format!(
                "dependency `{}` names `{}`, which is neither a directory here nor a git location nor a dotted registry version.\n\
                 Fix it in {MANIFEST}: `lagom add` records the source in the shape the build can resolve.",
                dep.name, dep.source
            )));
        }
        // lock version and hash win over the manifest
        let (version, want_hash) = lock
            .iter()
            .find(|l| l.name == dep.name)
            .and_then(|l| registry_pin(&l.source))
            .unwrap_or((dep.source.clone(), None));
        if !looks_like_version(&version) {
            return Err(CliError::Message(format!(
                "{} pins `{} {}`, which is not a dotted registry version.",
                LOCK, dep.name, version
            )));
        }
        let dest = ctx.vendor().join(format!("{}-{}", dep.name, version));
        let mut need = !dest.is_dir();
        if !need {
            if let Some(want) = &want_hash {
                let actual = super::registry::pack_hash(&dest).map_err(CliError::Message)?;
                if &actual != want {
                    // remove a stale or tampered pack so fetch must reproduce the pin
                    let _ = std::fs::remove_dir_all(&dest);
                    need = true;
                }
            }
        }
        if need && fetch_registry_pack(ctx, &dep.name, &version, want_hash.as_deref())?.is_none() {
            return Err(CliError::Message(format!(
                "dependency `{} {}` is recorded but not vendored, and no local registry has that pack.\n\
                 Publish/fetch it with a registry (`lagom publish --registry <dir>` and LAGOM_REGISTRY), or vendor it at {VENDOR_DIR}/{}-{}.",
                dep.name, version, dep.name, version
            )));
        }
    }
    Ok(())
}

/// Clone `url`, checking out the locked hash when HEAD differs; never substitute another commit.
fn refetch_at(
    dest: PathBuf,
    name: &str,
    manifest_source: &str,
    pin: Option<&str>,
) -> Result<(), CliError> {
    let url = manifest_source
        .strip_prefix("git+")
        .unwrap_or(manifest_source);
    clone_into(name, url, &dest)?;
    if let Some(want) = pin {
        let head = vendored_sha(&dest).unwrap_or_default();
        if head != want {
            let dest_str = dest.to_str().unwrap_or_default();
            if let Err(e) = git_capture(&["-C", dest_str, "fetch", "--depth", "1", "origin", want])
            {
                return Err(CliError::Message(format!(
                    "{} is pinned to {} in {LOCK}, but fetching that exact commit failed:\n{e}\n\nThe repository may have dropped it; re-pin with `lagom remove {name}` then `lagom add {name} {manifest_source}`.",
                    name,
                    wshort(want)
                )));
            }
            git_capture(&["-C", dest_str, "checkout", "--detach", want]).map_err(|e| {
                CliError::Message(format!(
                    "could not check out the pinned commit of {name}: {e}"
                ))
            })?;
            match vendored_sha(&dest) {
                Ok(t) if t == want => {}
                _ => {
                    return Err(CliError::Message(format!(
                        "{} is pinned to {} in {LOCK} but the vendored copy does not match — re-pin with `lagom remove {name}` then `lagom add {name} {manifest_source}`.",
                        name,
                        wshort(want)
                    )));
                }
            }
        }
    }
    let sources = list_lagom(&dest);
    if sources.is_empty() {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(CliError::Message(format!(
            "refetched {name} from {url} but it contains no .lagom sources — not a Lagom package."
        )));
    }
    Ok(())
}

fn wshort(sha: &str) -> String {
    sha.chars().take(12).collect()
}

fn list_lagom(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("lagom") {
                out.push(p);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lagom_pkg_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_remove_round_trip() {
        let dir = tmpdir("roundtrip");
        let dep_dir = dir.join("helpers");
        std::fs::create_dir_all(&dep_dir).unwrap();
        std::fs::write(
            dep_dir.join("util.lagom"),
            "function twice\n    takes number called n\n    gives back n times 2\n",
        )
        .unwrap();
        let deps = vec![Dependency {
            name: "helpers".into(),
            source: "helpers".into(),
        }];
        write_lock_in(&dir, &deps).unwrap();
        let lock = std::fs::read_to_string(dir.join(LOCK)).unwrap();
        assert!(lock.contains("helpers = \"helpers\""), "{lock}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_sources_include_dependency_then_project() {
        let dir = tmpdir("merge");
        let dep_dir = dir.join("helpers");
        std::fs::create_dir_all(&dep_dir).unwrap();
        std::fs::write(
            dep_dir.join("util.lagom"),
            "function twice\n    takes number called n\n    gives back n times 2\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\nhelpers = \"helpers\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("main.lagom"), "say twice 21\n").unwrap();
        let (merged, files) = merged_sources(&context(&dir)).expect("merged");
        let dep_pos = merged.find("gives back n times 2").expect("dep source");
        let main_pos = merged.find("say twice 21").expect("main source");
        assert!(dep_pos < main_pos);
        assert_eq!(files.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_sources_are_recognized_and_path_names_are_not() {
        assert!(is_git_source("git+https://github.com/o/r"));
        assert!(is_git_source("git+../a/local/path"));
        assert!(is_git_source("https://host.com/r.git"));
        assert!(is_git_source("git@host:team/repo.git"));
        assert!(is_git_source("file:///srv/packages/cards"));
        assert!(!is_git_source("0.1.0"));
        assert!(!is_git_source("helpers"));
    }

    #[test]
    fn shorthand_expands_only_when_the_path_is_absent() {
        let dir = tmpdir("shorthand");
        let sampled = dir.join("owner").join("repo");
        std::fs::create_dir_all(&sampled).unwrap();
        let slashed = |p: &std::path::Path| p.to_string_lossy().replace('\\', "/");
        assert_eq!(github_shorthand(&slashed(&sampled)), None);
        assert_eq!(
            github_shorthand(&slashed(&sampled.parent().unwrap().join("repo"))),
            None
        );
        assert_eq!(
            github_shorthand("cards/deck").as_deref(),
            Some("https://github.com/cards/deck")
        );
        assert_eq!(github_shorthand("0.1.0"), None);
        assert_eq!(github_shorthand("owner/a/b"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn versions_are_versions() {
        assert!(looks_like_version("0.1.0"));
        assert!(looks_like_version("2.0"));
        assert!(!looks_like_version("0.1.0-rc1"));
        assert!(!looks_like_version("helpers"));
    }

    #[test]
    fn lock_round_trips_and_tolerates_pins() {
        let dir = tmpdir("lockpins");
        let deps = vec![
            Dependency {
                name: "cards".into(),
                source: "git+https://host/o/r@abc123def456".into(),
            },
            Dependency {
                name: "helpers".into(),
                source: "helpers".into(),
            },
        ];
        write_lock_in(&dir, &deps).unwrap();
        let lock = read_lock(&dir);
        assert_eq!(lock.len(), 2);
        assert!(
            lock.iter()
                .any(|d| d.name == "cards" && d.source.ends_with("@abc123def456")),
            "pin survives the lock round trip"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_sources_resolves_git_deps_from_the_vendor_dir() {
        let dir = tmpdir("gitmerge");
        let vendored = dir.join(VENDOR_DIR).join("cards");
        std::fs::create_dir_all(&vendored).unwrap();
        std::fs::write(
            vendored.join("cards.lagom"),
            "function suit name\n    returns text\n    gives back \"hearts\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\ncards = \"git+https://host/o/r\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("main.lagom"), "say suit name\n").unwrap();
        let (merged, files) = merged_sources(&context(&dir)).expect("merged");
        assert!(merged.contains("gives back \"hearts\""), "{merged}");
        assert_eq!(files.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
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
            "lagom_pkg_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn valid_package_name_accepts_identifier_shapes() {
        for name in ["a", "cards", "math_utils", "math-utils", "a1", "_private", "A-B_9"] {
            assert!(valid_package_name(name), "{name} should be valid");
        }
    }

    #[test]
    fn valid_package_name_rejects_traversal_and_operators() {
        for name in [
            "", "-lead", "a b", "a.b", "a/b", "a\\b", "a=b", "a#b", "a\nb", "é",
            "../x", ".", "..", "a:b",
        ] {
            assert!(!valid_package_name(name), "{name:?} should be rejected");
        }
    }

    #[test]
    fn valid_member_path_accepts_nested_relative_paths() {
        for path in ["app", "crates/core", "a/b/c", "my-app", "_x"] {
            assert!(valid_member_path(path), "{path} should be valid");
        }
    }

    #[test]
    fn valid_member_path_rejects_absolute_and_parent_paths() {
        for path in [
            "", "/app", "\\app", "C:\\app", "C:app", "../app", "a/../b", "./app",
            "a//b", "a/", "/", "..", ".",
        ] {
            assert!(!valid_member_path(path), "{path:?} should be rejected");
        }
    }

    #[test]
    fn registry_pin_parses_versions_with_and_without_hash() {
        assert_eq!(registry_pin("0.1.0"), Some(("0.1.0".into(), None)));
        assert_eq!(
            registry_pin("2.3@sha256:abcdef"),
            Some(("2.3".into(), Some("sha256:abcdef".into())))
        );
        assert_eq!(registry_pin("helpers"), None);
        assert_eq!(registry_pin("git+https://host/o/r@abc"), None);
        assert_eq!(registry_pin("0.1.0-rc1"), None);
        assert_eq!(registry_pin(""), None);
        assert_eq!(registry_pin("1"), None);
    }

    #[test]
    fn looks_like_version_accepts_two_or_three_numeric_parts() {
        for v in ["0.1", "0.1.0", "10.20.30", "1.0", "0.0.0", "999.1"] {
            assert!(looks_like_version(v), "{v} should be a version");
        }
        for v in ["1", "1.2.3.4", "1.", ".1", "1..2", "v1.0", "1.0-rc1", "1.0+build", "", "a.b"] {
            assert!(!looks_like_version(v), "{v:?} should not be a version");
        }
    }

    #[test]
    fn version_triple_pads_missing_parts_and_strips_suffixes() {
        assert_eq!(version_triple("1"), Some([1, 0, 0]));
        assert_eq!(version_triple("1.2"), Some([1, 2, 0]));
        assert_eq!(version_triple("1.2.3"), Some([1, 2, 3]));
        assert_eq!(version_triple("1.2.3-rc1"), Some([1, 2, 3]));
        assert_eq!(version_triple("1.2.3+build"), Some([1, 2, 3]));
        assert_eq!(version_triple(" 1.2.3 "), Some([1, 2, 3]));
        assert_eq!(version_triple("1.2.3.4"), None);
        assert_eq!(version_triple("1.x"), None);
        assert_eq!(version_triple(""), None);
        assert_eq!(version_triple("1."), None);
    }

    #[test]
    fn strip_comment_respects_quoted_hashes_and_escapes() {
        assert_eq!(strip_comment("key = \"#not a comment\" # comment"), "key = \"#not a comment\"");
        assert_eq!(strip_comment("# whole line"), "");
        assert_eq!(strip_comment("no comment  "), "no comment");
        assert_eq!(strip_comment("a = \"x\\\"#y\" # tail"), "a = \"x\\\"#y\"");
        assert_eq!(strip_comment("a = \"esc\\\" # still quoted"), "a = \"esc\\\" # still quoted");
    }

    #[test]
    fn quote_and_unquote_roundtrip_special_characters() {
        for value in [
            "plain",
            "with space",
            "with \"quotes\"",
            "back\\slash",
            "line\nbreak",
            "tab\there",
            "carriage\rreturn",
            "'",
            "",
        ] {
            let encoded = quote(value);
            assert!(encoded.starts_with('"') && encoded.ends_with('"'), "{encoded}");
            assert_eq!(unquote(&encoded), value, "roundtrip for {value:?}");
        }
    }

    #[test]
    fn unquote_handles_bare_values_unknown_escapes_and_trailing_backslash() {
        assert_eq!(unquote("bare"), "bare");
        assert_eq!(unquote("  \"spaced\"  "), "spaced");
        assert_eq!(unquote("\"a\\qb\""), "aqb");
        assert_eq!(unquote("\"tail\\\\\""), "tail\\");
        assert_eq!(unquote("\"unterminated"), "\"unterminated");
    }

    #[test]
    fn read_dependencies_parses_only_the_dependencies_table() {
        let dir = tmpdir("deps");
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\n# comment\nhelpers = \"../helpers\"\ncards = \"git+https://host/o/r\" # pin later\nempty = \"\"\n\n[other]\nignored = \"nope\"\n",
        )
        .unwrap();
        let deps = read_dependencies(&dir);
        assert_eq!(
            deps,
            vec![
                Dependency { name: "helpers".into(), source: "../helpers".into() },
                Dependency { name: "cards".into(), source: "git+https://host/o/r".into() },
                Dependency { name: "empty".into(), source: "".into() },
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_dependencies_handles_missing_manifest_and_spacing() {
        let dir = tmpdir("depsmissing");
        assert!(read_dependencies(&dir).is_empty());
        std::fs::write(
            dir.join(MANIFEST),
            "[dependencies]\n  spaced   =   \"value\"  \nmalformed line\n",
        )
        .unwrap();
        assert_eq!(
            read_dependencies(&dir),
            vec![Dependency { name: "spaced".into(), source: "value".into() }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_lock_sorts_names_and_roundtrips_quotes() {
        let dir = tmpdir("writelock");
        let deps = vec![
            Dependency { name: "zeta".into(), source: "1.0.0".into() },
            Dependency { name: "alpha".into(), source: "git+https://host/a\".b".into() },
            Dependency { name: "mid".into(), source: "path/with space".into() },
        ];
        write_lock_in(&dir, &deps).unwrap();
        let text = std::fs::read_to_string(dir.join(LOCK)).unwrap();
        let alpha = text.find("alpha =").unwrap();
        let mid = text.find("mid =").unwrap();
        let zeta = text.find("zeta =").unwrap();
        assert!(alpha < mid && mid < zeta, "{text}");
        assert!(text.starts_with("# Lagom.lock"), "{text}");
        let lock = read_lock(&dir);
        assert_eq!(
            lock,
            vec![
                Dependency { name: "alpha".into(), source: "git+https://host/a\".b".into() },
                Dependency { name: "mid".into(), source: "path/with space".into() },
                Dependency { name: "zeta".into(), source: "1.0.0".into() },
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_lock_skips_blank_lines_and_records_raw_shapes() {
        let dir = tmpdir("readlock");
        std::fs::write(
            dir.join(LOCK),
            "# comment\n\n = \"nameless\"\ncards = \"git+https://host/o/r@abc123\" # pinned\nnoeq\n",
        )
        .unwrap();
        assert_eq!(
            read_lock(&dir),
            vec![Dependency {
                name: "cards".into(),
                source: "git+https://host/o/r@abc123".into()
            }]
        );
        assert!(read_lock(&tmpdir("nolock")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_sources_recognize_transports_and_skip_versions_and_paths() {
        for s in [
            "git+https://host/r",
            "git+../local",
            "http://host/r",
            "https://host/r",
            "ssh://host/r",
            "git@host:team/r.git",
            "file:///srv/r",
            "host/r.git",
        ] {
            assert!(is_git_source(s), "{s} should be git");
        }
        for s in ["0.1.0", "1", "helpers", "../helpers", "./x", "r.tar"] {
            assert!(!is_git_source(s), "{s} should not be git");
        }
    }

    #[test]
    fn github_shorthand_requires_one_slash_and_no_url_or_space() {
        assert_eq!(github_shorthand("cards/deck"), Some("https://github.com/cards/deck".into()));
        assert_eq!(github_shorthand("owner/a/b"), None);
        assert_eq!(github_shorthand("owner/"), None);
        assert_eq!(github_shorthand("/repo"), None);
        assert_eq!(github_shorthand("justname"), None);
        assert_eq!(github_shorthand("https://github.com/a/b"), None);
        assert_eq!(github_shorthand("git@host:a/b"), None);
        assert_eq!(github_shorthand("a b/c"), None);
        assert_eq!(github_shorthand("owner/re po"), None);
    }

    #[test]
    fn quoted_names_extracts_every_complete_pair() {
        assert_eq!(
            quoted_names("members = [\"a\", \"b\", \"c\"]"),
            vec!["a", "b", "c"]
        );
        assert_eq!(quoted_names("members = [\"\", \"x\"]"), vec!["x"]);
        assert_eq!(quoted_names("members = [\"open"), Vec::<String>::new());
        assert_eq!(quoted_names("no quotes"), Vec::<String>::new());
        assert_eq!(quoted_names("\"a\" \"b\""), vec!["a", "b"]);
    }

    #[test]
    fn workspace_members_reads_single_and_multiline_lists() {
        let dir = tmpdir("ws");
        std::fs::write(
            dir.join(MANIFEST),
            "[workspace] # shared\nmembers = [\"app\", \"core\"]\n",
        )
        .unwrap();
        assert_eq!(workspace_members(&dir), Some(vec!["app".into(), "core".into()]));
        std::fs::write(
            dir.join(MANIFEST),
            "[workspace]\nmembers = [\n  \"app\", # first\n  \"core\",\n]\n",
        )
        .unwrap();
        assert_eq!(workspace_members(&dir), Some(vec!["app".into(), "core".into()]));
        std::fs::write(dir.join(MANIFEST), "[workspace]\nmembers = []\n").unwrap();
        assert_eq!(workspace_members(&dir), Some(vec![]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_members_returns_none_without_a_workspace_table() {
        let dir = tmpdir("nows");
        std::fs::write(dir.join(MANIFEST), "[package]\nname = \"app\"\n").unwrap();
        assert_eq!(workspace_members(&dir), None);
        assert_eq!(workspace_members(&tmpdir("missingmanifest")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_root_walks_up_to_the_nearest_workspace() {
        let root = tmpdir("wsroot");
        let member = root.join("crates").join("core");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(root.join(MANIFEST), "[workspace]\nmembers = [\"crates/core\"]\n").unwrap();
        std::fs::write(member.join(MANIFEST), "[package]\nname = \"core\"\n").unwrap();
        assert_eq!(workspace_root(&member), Some(root.clone()));
        assert_eq!(
            context(&member),
            Context { package: member.clone(), root: root.clone() }
        );
        assert!(context(&root).is_virtual_workspace());
        assert!(!context(&member).is_virtual_workspace());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_with_its_own_package_is_not_virtual() {
        let root = tmpdir("wsownpkg");
        std::fs::write(
            root.join(MANIFEST),
            "[workspace]\nmembers = [\"a\"]\n\n[package]\nname = \"root\"\n",
        )
        .unwrap();
        let ctx = context(&root);
        assert!(!ctx.is_virtual_workspace());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_error_lists_members_or_explains_the_empty_list() {
        let root = tmpdir("wserr");
        std::fs::write(root.join(MANIFEST), "[workspace]\nmembers = []\n").unwrap();
        let ctx = context(&root);
        match workspace_error(&ctx) {
            CliError::Message(m) => {
                assert!(m.contains("workspace root, not a package"), "{m}");
                assert!(m.contains("no members declared yet"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(root.join(MANIFEST), "[workspace]\nmembers = [\"app\", \"core\"]\n").unwrap();
        match workspace_error(&context(&root)) {
            CliError::Message(m) => {
                assert!(m.contains("cd app && lagom <command>"), "{m}");
                assert!(m.contains("cd core && lagom <command>"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn declares_unsafe_only_honors_the_package_table_flag() {
        let dir = tmpdir("declaresunsafe");
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"x\"\ncontains unsafe = true\n",
        )
        .unwrap();
        assert!(declares_unsafe(&dir));
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"x\"\n  contains   UNSAFE  =  TRUE  # declared\n",
        )
        .unwrap();
        assert!(declares_unsafe(&dir));
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"x\"\n\n[dependencies]\ncontains unsafe = true\n",
        )
        .unwrap();
        assert!(!declares_unsafe(&dir));
        std::fs::write(dir.join(MANIFEST), "[package]\ncontains unsafe = false\n").unwrap();
        assert!(!declares_unsafe(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn contains_unsafe_lexes_lagom_sources_ignoring_comments_and_strings() {
        let dir = tmpdir("containsunsafe");
        std::fs::write(dir.join("a.lagom"), "# unsafe in a comment\nsay \"unsafe words\"\n").unwrap();
        assert!(!contains_unsafe(&dir));
        std::fs::write(
            dir.join("b.lagom"),
            "unsafe because calling libc\n    say \"x\"\n",
        )
        .unwrap();
        assert!(contains_unsafe(&dir));
        let nested = tmpdir("containsunsafe_nested");
        std::fs::create_dir_all(nested.join("sub")).unwrap();
        std::fs::write(nested.join("sub").join("x.lagom"), "unsafe because x\n    say 1\n").unwrap();
        assert!(!contains_unsafe(&nested), "nested directories are not package sources");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&nested);
    }

    #[test]
    fn merged_sources_orders_multiple_dependencies_before_the_package() {
        let dir = tmpdir("multimerge");
        for (name, text) in [
            ("zebra", "function zebra value\n    returns number\n    gives back 1\n"),
            ("alpha", "function alpha value\n    returns number\n    gives back 2\n"),
        ] {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("lib.lagom"), text).unwrap();
        }
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\nzebra = \"zebra\"\nalpha = \"alpha\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("main.lagom"), "say alpha value + zebra value\n").unwrap();
        let (merged, files) = merged_sources(&context(&dir)).unwrap();
        let zebra = merged.find("zebra value").unwrap();
        let alpha = merged.find("alpha value").unwrap();
        let main = merged.find("say alpha value").unwrap();
        assert!(zebra < alpha && alpha < main, "declaration order then project: {merged}");
        assert_eq!(files.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_sources_returns_none_when_no_sources_exist() {
        let dir = tmpdir("emptymerge");
        assert!(merged_sources(&context(&dir)).is_none());
        std::fs::write(dir.join(MANIFEST), "[package]\nname = \"app\"\n").unwrap();
        assert!(merged_sources(&context(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_dependency_accepts_duplicates_with_same_source_and_rejects_conflicts() {
        let mut out = Vec::new();
        let a = Dependency { name: "cards".into(), source: "1.0".into() };
        push_dependency(&mut out, a.clone()).unwrap();
        push_dependency(&mut out, a).unwrap();
        assert_eq!(out.len(), 1);
        match push_dependency(
            &mut out,
            Dependency { name: "cards".into(), source: "2.0".into() },
        ) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("two workspace packages declare `cards`"), "{m}");
                assert!(m.contains("1.0") && m.contains("2.0"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        match push_dependency(
            &mut out,
            Dependency { name: "bad name".into(), source: "x".into() },
        ) {
            Err(CliError::Message(m)) => assert!(m.contains("not a valid package name"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn collect_dependencies_unions_members_and_replaces_the_current_packages_row() {
        let root = tmpdir("collectdeps");
        let app = root.join("app");
        let core = root.join("core");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(
            root.join(MANIFEST),
            "[workspace]\nmembers = [\"app\", \"core\"]\n",
        )
        .unwrap();
        std::fs::write(
            app.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\ncards = \"1.0.0\"\nshared = \"1.0.0\"\n",
        )
        .unwrap();
        std::fs::write(
            core.join(MANIFEST),
            "[package]\nname = \"core\"\n\n[dependencies]\nshared = \"1.0.0\"\ncore dep = \"bad name\"\n",
        )
        .unwrap();
        let ctx = context(&app);
        match all_dependencies(&ctx) {
            Err(CliError::Message(m)) => assert!(m.contains("not a valid package name"), "{m}"),
            other => panic!("invalid member dep must fail, got {other:?}"),
        }
        std::fs::write(
            core.join(MANIFEST),
            "[package]\nname = \"core\"\n\n[dependencies]\nshared = \"1.0.0\"\n",
        )
        .unwrap();
        let deps = all_dependencies(&ctx).unwrap();
        assert_eq!(deps.len(), 2);
        assert!(deps.iter().any(|d| d.name == "cards"));
        assert!(deps.iter().any(|d| d.name == "shared"));
        let replaced = collect_dependencies(
            &ctx,
            Some(&Dependency { name: "cards".into(), source: "2.0.0".into() }),
        )
        .unwrap();
        assert!(replaced.iter().any(|d| d.name == "cards" && d.source == "2.0.0"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_vendored_checks_path_and_registry_dependency_shapes() {
        let dir = tmpdir("ensurevend");
        let ctx = context(&dir);
        assert!(ensure_vendored(&ctx).is_ok(), "no deps is a no-op");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\nreal = \"real\"\n",
        )
        .unwrap();
        assert!(ensure_vendored(&ctx).is_ok(), "existing path dep is fine");
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\nghost = \"nowhere/at/all\"\n",
        )
        .unwrap();
        match ensure_vendored(&ctx) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("dependency `ghost"), "{m}");
                assert!(m.contains("neither a directory"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(
            dir.join(MANIFEST),
            "[package]\nname = \"app\"\n\n[dependencies]\nmathutils = \"0.1.0\"\n",
        )
        .unwrap();
        match ensure_vendored(&ctx) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("mathutils 0.1.0"), "{m}");
                assert!(m.contains("not vendored"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dependency_dir_resolves_path_git_and_registry_shapes() {
        let root = tmpdir("depdir");
        let pkg = root.join("app");
        std::fs::create_dir_all(pkg.join("local")).unwrap();
        std::fs::create_dir_all(root.join(VENDOR_DIR).join("cards")).unwrap();
        std::fs::create_dir_all(root.join(VENDOR_DIR).join("math-0.1.0")).unwrap();
        assert_eq!(
            dependency_dir(&pkg, &root, &Dependency { name: "local".into(), source: "local".into() }),
            Some(pkg.join("local"))
        );
        assert_eq!(
            dependency_dir(&pkg, &root, &Dependency { name: "cards".into(), source: "git+https://host/r".into() }),
            Some(root.join(VENDOR_DIR).join("cards"))
        );
        assert_eq!(
            dependency_dir(&pkg, &root, &Dependency { name: "math".into(), source: "0.1.0".into() }),
            Some(root.join(VENDOR_DIR).join("math-0.1.0"))
        );
        assert_eq!(
            dependency_dir(&pkg, &root, &Dependency { name: "math".into(), source: "0.2.0".into() }),
            None
        );
        assert_eq!(
            dependency_dir(&pkg, &root, &Dependency { name: "bad name".into(), source: "local".into() }),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_dependencies_replaces_the_table_wholesale() {
        let dir = tmpdir("writedeps");
        std::fs::write(
            dir.join(MANIFEST),
            "# top\n[package]\nname = \"app\"\n\n[dependencies]\nold = \"1.0.0\"\n\n[extra]\nkept = \"yes\"\n",
        )
        .unwrap();
        write_dependencies(
            &dir,
            &[
                Dependency { name: "new".into(), source: "../new".into() },
                Dependency { name: "cards".into(), source: "git+https://host/o/r".into() },
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
        assert!(text.contains("[dependencies]\nnew = \"../new\"\ncards = \"git+https://host/o/r\"\n"), "{text}");
        assert!(!text.contains("old ="), "old rows are replaced: {text}");
        assert!(text.contains("[extra]\nkept = \"yes\""), "other tables survive: {text}");
        std::fs::write(dir.join(MANIFEST), "[package]\nname = \"app\"\n").unwrap();
        write_dependencies(&dir, &[Dependency { name: "one".into(), source: "1".into() }]).unwrap();
        let text = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
        assert!(text.contains("[dependencies]\none = \"1\""), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
