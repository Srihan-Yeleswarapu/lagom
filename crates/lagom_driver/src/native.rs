// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Native backend: source -> object -> executable, runtime rlib lookup, and the rustc link step.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::pipeline::{frontend, FrontendError};

/// Compiled object plus front-end facts for test-only programs.
pub struct CompiledObject {
    pub object: Vec<u8>,
    pub has_entry: bool,
    pub test_count: usize,
    /// 17.2: system libraries to link (`sqlite3`, `m`), in order.
    pub link_libraries: Vec<String>,
    pub exports: Vec<lagom_lir::LirExport>,
    pub export_structs: Vec<lagom_lir::LirExportStruct>,
}

/// `no_pdb` drops debug info at object level (default true).
pub fn compile_object(src: &str, dev: bool, no_pdb: bool) -> Result<CompiledObject, FrontendError> {
    compile_object_target(src, dev, no_pdb, None)
}

/// Cross-target object compile; linking still needs a runtime for that target.
pub fn compile_object_target(
    src: &str,
    dev: bool,
    no_pdb: bool,
    target: Option<&str>,
) -> Result<CompiledObject, FrontendError> {
    let mut fe = frontend(src)?;
    // 26.5/D-32: dev records provenance, release strips all probes (doc 08)
    lagom_mir::instrument(
        &mut fe.mir,
        if dev {
            lagom_mir::LomConfig::DEV
        } else {
            lagom_mir::LomConfig::RELEASE
        },
    );
    let target_is_windows = target.map(|t| t.contains("windows")).unwrap_or(cfg!(windows));
    let link_libraries: Vec<String> = if fe.mir.first_foreign_call().is_some() {
        let mut libs: Vec<String> = fe
            .mir
            .foreign
            .iter()
            .map(|f| f.library.strip_prefix("lib").unwrap_or(&f.library).to_string())
            // C and math routines live in the CRT/MSVC libraries on Windows
            .filter(|lib| !(target_is_windows && (lib == "c" || lib == "m")))
            .collect();
        libs.sort();
        libs.dedup();
        libs
    } else {
        Vec::new()
    };
    // LIR traps carry 1-based source lines
    lagom_lir::set_source(src);
    let lir = lagom_lir::lower(&fe.mir, dev);
    let object =
        lagom_codegen::compile(&lir, src, dev, no_pdb, target).map_err(|e| FrontendError::Internal {
            stage: "codegen",
            message: e,
        })?;
    Ok(CompiledObject {
        object,
        has_entry: fe.has_entry,
        test_count: fe.test_count,
        link_libraries,
        exports: lir.exports.clone(),
        export_structs: lir.export_structs.clone(),
    })
}

/// Generates the rustc shim that becomes `main`: init, run, exit with code.
const SHIM: &str = r#"
fn main() {
    let code = lagom_rt::__lagom_start();
    std::process::exit(code);
}
"#;

// rustc-version stamp

/// rlibs are rustc-version-specific (E0514); shipped bundles carry `lib/lagom/rustc.txt`.
const RUSTC_STAMP: &str = "rustc.txt";

fn local_rustc() -> Option<String> {
    let out = Command::new("rustc")
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.trim().to_string())
}

/// Locate the runtime rlib: env `LAGOM_RT_LIB`, bundled `lib/lagom/`, workspace target dir.
/// Isolated target dir avoids wrong shared deps (E0460); rebuilds when sources are newer and on rustc stamp mismatch.
fn runtime_rlib() -> Result<(PathBuf, PathBuf), String> {
    if let Ok(path) = std::env::var("LAGOM_RT_LIB") {
        let p = PathBuf::from(path);
        if !p.exists() {
            return Err(format!(
                "LAGOM_RT_LIB points at {}, which does not exist.",
                p.display()
            ));
        }
        let deps = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        return Ok((p, deps));
    }
    if let Some(found) = bundled_rlib() {
        return Ok(found);
    }
    // no usable bundle: try workspace rebuild, then snapshot sources with plain rustc
    let snapshot_available = snapshot_fallback_available();
    match workspace_rlib() {
        Ok(found) => Ok(found),
        Err(e) => {
            if snapshot_available {
                if let Some((rlib, deps)) = snapshot_rlib() {
                    if build_runtime_from_source(&rlib, None).is_ok() {
                        return Ok((rlib, deps));
                    }
                }
            }
            Err(e)
        }
    }
}

/// Runtime for a target triple (cross builds live under target/lagom-rt/<triple>/).
fn runtime_rlib_target(target: Option<&str>) -> Result<(PathBuf, PathBuf), String> {
    let Some(triple) = target else {
        return runtime_rlib();
    };
    if let Ok(path) = std::env::var("LAGOM_RT_LIB") {
        let p = PathBuf::from(path);
        if !p.exists() {
            return Err(format!(
                "LAGOM_RT_LIB points at {}, which does not exist.",
                p.display()
            ));
        }
        let deps = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        return Ok((p, deps));
    }
    cross_runtime_rlib(triple)
}

/// Build runtime for `triple`; artifacts are keyed by triple, not shared.
fn cross_runtime_rlib(triple: &str) -> Result<(PathBuf, PathBuf), String> {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let workspace = Path::new(manifest).join("../..");
    // installed binary has no checkout: build from bundled snapshot sources
    if !workspace.join("Cargo.toml").is_file() {
        if let Some((rlib, deps)) = snapshot_rlib_for_target(triple) {
            if build_runtime_from_source(&rlib, Some(triple)).is_ok() {
                return Ok((rlib, deps));
            }
        }
    }
    let target_root = workspace.join("target/lagom-rt");
    let rt_dir = target_root.join(triple).join(env!("LAGOM_RT_PROFILE"));
    let rlib = rt_dir.join("liblagom_rt.rlib");
    let stale = mtime(&rlib)
        .map(|rm| runtime_sources().iter().any(|s| mtime(s).map(|sm| sm > rm).unwrap_or(true)))
        .unwrap_or(true);
    if !rlib.exists() || stale || !deps_ready(&rt_dir) {
        let mut cmd = Command::new("cargo");
        cmd.args([
            "build",
            "-p",
            "lagom_rt",
            "--target",
            triple,
            "--message-format=json",
        ]);
        if env!("LAGOM_RT_PROFILE") == "release" {
            cmd.arg("--release");
        }
        let output = cmd
            .env("CARGO_TARGET_DIR", &target_root)
            .current_dir(&workspace)
            .output()
            .map_err(|e| format!("could not run cargo to build the runtime for {triple}: {e}"))?;
        if !output.status.success() {
            let tail = String::from_utf8_lossy(&output.stderr);
            let tail: Vec<&str> = tail.lines().rev().take(60).collect();
            let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
            return Err(format!(
                "the Lagom runtime could not be built for `{triple}` (cargo build -p lagom_rt --target {triple} failed):\n{tail}\n\nInstall the target's Rust standard library (`rustup target add {triple}`) and try again."
            ));
        }
        materialize_deps(&rt_dir, &output.stdout)?;
    }
    if rlib.exists() {
        return Ok((rlib, rt_dir.join("deps")));
    }
    Err(format!(
        "the Lagom runtime for `{triple}` was not produced at {}.",
        rlib.display()
    ))
}

/// Bundled copies next to the binary: built snapshot first, then the shipped rlib.
/// Candidate must match this rustc's stamp and, if shipped, be newer than runtime sources.
fn bundled_rlib() -> Option<(PathBuf, PathBuf)> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let lib_dir = exe_dir.join("lib/lagom");
    let local = local_rustc();
    let stamped_for_this_rustc = |stamp_path: &Path| {
        std::fs::read_to_string(stamp_path)
            .map(|s| Some(s.trim()) == local.as_deref())
            .unwrap_or(false)
    };
    let built = lib_dir.join("built").join(env!("LAGOM_RT_PROFILE"));
    let built_rlib = built.join("liblagom_rt.rlib");
    if built_rlib.exists() && stamped_for_this_rustc(&built.join(RUSTC_STAMP)) {
        if !newer_sources_exist(&built_rlib) {
            return Some((built_rlib, built));
        }
    }
    let rlib = lib_dir.join("liblagom_rt.rlib");
    if rlib.exists()
        && stamped_for_this_rustc(&lib_dir.join(RUSTC_STAMP))
        && deps_ready(&lib_dir)
    {
        if !newer_sources_exist(&rlib) {
            return Some((rlib, lib_dir.join("deps")));
        }
    }
    None
}

/// True if any runtime source is newer than `rlib`.
fn newer_sources_exist(rlib: &Path) -> bool {
    let rm = match mtime(rlib) {
        Some(rm) => rm,
        None => return true,
    };
    runtime_sources()
        .iter()
        .any(|s| mtime(s).map(|sm| sm > rm).unwrap_or(false))
}

/// True if the package ships snapshot sources (enables the rustc-only rebuild).
fn snapshot_fallback_available() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lib/lagom/src/lagom_rt")))
        .map(|p| p.is_dir())
        .unwrap_or(false)
}

/// Workspace isolated target dir runtime rlib; rebuilds when sources are newer.
fn workspace_rlib() -> Result<(PathBuf, PathBuf), String> {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let workspace = Path::new(manifest).join("../..");
    let rt_dir = workspace.join(format!("target/lagom-rt/{}", env!("LAGOM_RT_PROFILE")));
    let rlib = rt_dir.join("liblagom_rt.rlib");
    let stale = mtime(&rlib)
        .map(|rm| runtime_sources().iter().any(|s| mtime(s).map(|sm| sm > rm).unwrap_or(true)))
        .unwrap_or(true);
    if !rlib.exists() || stale || !deps_ready(&rt_dir) {
        build_runtime(&workspace, env!("LAGOM_RT_PROFILE"), &rt_dir, &[])?;
    }
    if rlib.exists() {
        return Ok((rlib, rt_dir.join("deps")));
    }
    Err(
        "the Lagom runtime library could not be built (cargo build -p lagom_rt failed). \
         Run `cargo build` in the workspace to see the error, or set LAGOM_RT_LIB."
            .to_string(),
    )
}

/// Rebuild from the package snapshot at `lib/lagom/src/` with plain rustc, stamping `built/<profile>/`.
fn snapshot_rlib() -> Option<(PathBuf, PathBuf)> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let lib_dir = exe_dir.join("lib/lagom");
    if !lib_dir.join("src").join("lagom_rt").is_dir() {
        return None;
    }
    let out_dir = lib_dir.join("built").join(env!("LAGOM_RT_PROFILE"));
    std::fs::create_dir_all(&out_dir).ok()?;
    Some((out_dir.join("liblagom_rt.rlib"), out_dir.clone()))
}

/// Snapshot runtime for a cross target, keyed under `built/<triple>/`.
fn snapshot_rlib_for_target(triple: &str) -> Option<(PathBuf, PathBuf)> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let lib_dir = exe_dir.join("lib/lagom");
    if !lib_dir.join("src").join("lagom_rt").is_dir() {
        return None;
    }
    let out_dir = lib_dir
        .join("built")
        .join(triple)
        .join(env!("LAGOM_RT_PROFILE"));
    std::fs::create_dir_all(&out_dir).ok()?;
    Some((out_dir.join("liblagom_rt.rlib"), out_dir.clone()))
}

/// Compile one snapshot crate with plain rustc, naming earlier crates via `--extern`.
fn compile_snapshot_crate(
    name: &str,
    src_dir: &Path,
    out_dir: &Path,
    externs: &[(&str, &Path)],
    target: Option<&str>,
) -> Result<(), ()> {
    let mut cmd = Command::new("rustc");
    if let Some(triple) = target {
        cmd.args(["--target", triple]);
    }
    cmd.arg("--edition")
        .arg("2021")
        .args(["--crate-name", name])
        .args(["--crate-type", "rlib"])
        .arg("-O")
        .args(["--out-dir", &out_dir.display().to_string()])
        .args(["-L", &format!("dependency={}", out_dir.display())]);
    for (dep, path) in externs {
        cmd.args(["--extern", &format!("{dep}={}", path.display())]);
    }
    let out = cmd.arg(src_dir.join("lib.rs")).output().map_err(|_| ())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(())
    }
}

/// Snapshot runtime crates in dependency order; builder and tests share this list.
const SNAPSHOT_CHAIN: [&str; 7] = [
    "lagom_diagnostics",
    "lagom_ast",
    "lagom_sema",
    "lagom_hir",
    "lagom_mir",
    "lagom_batteries",
    "lagom_rt",
];

/// Build the full snapshot chain (diagnostics through rt) with plain rustc into `out_dir`.
fn build_snapshot_chain(
    src_root: &Path,
    out_dir: &Path,
    target: Option<&str>,
) -> Result<(), ()> {
    let mut built: Vec<(&str, PathBuf)> = Vec::new();
    for name in SNAPSHOT_CHAIN {
        let externs: Vec<(&str, &Path)> =
            built.iter().map(|(n, p)| (*n, p.as_path())).collect();
        compile_snapshot_crate(name, &src_root.join(name), out_dir, &externs, target)?;
        built.push((name, out_dir.join(format!("lib{name}.rlib"))));
    }
    Ok(())
}

/// Rebuild the runtime from snapshot sources into `built/<profile>/` and stamp it.
fn build_runtime_from_source(rt_rlib: &Path, target: Option<&str>) -> Result<(), ()> {
    // find the `built` ancestor: locates lib/lagom/src for host and cross layouts
    let out_dir = rt_rlib.parent().ok_or(())?;
    let lib_dir = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "built"))
        .ok_or(())?
        .parent()
        .ok_or(())?;
    let src_root = lib_dir.join("src").canonicalize().map_err(|_| ())?;
    build_snapshot_chain(&src_root, out_dir, target)?;
    if let Some(host) = local_rustc() {
        let _ = std::fs::write(out_dir.join(RUSTC_STAMP), host);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unique scratch dir: pid salt stops racing builds from sharing an exe path.
    #[test]
    fn native_build_never_collides_within_one_tick() {
        // same pid + tick collision test: collect dirs while the builds are alive
        let hits = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<std::path::PathBuf>::new(),
        ));
        let mut joins = Vec::new();
        for _ in 0..8 {
            let hits = hits.clone();
            joins.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    let b = NativeBuild::new("main").expect("scratch dir");
                    hits.lock().unwrap().insert(b.dir.clone());
                    drop(b); // the Drop removes the dir; the path is pinned
                }
            }));
        }
        for j in joins {
            j.join().expect("builder thread");
        }
        let count = hits.lock().unwrap().len();
        assert_eq!(
            count, 400,
            "same-label builders must all get distinct scratch dirs, got {count}"
        );
    }

    /// Snapshot fallback premise: the seven runtime crates build with plain rustc and link like cargo rlibs.
    #[test]
    fn snapshot_chain_builds_and_links_the_shim() {
        let base = std::env::temp_dir().join(format!(
            "lagom-snapshot-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src_root = base.join("src");
        let out_dir = base.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        for name in SNAPSHOT_CHAIN {
            let dir = src_root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = env!("CARGO_MANIFEST_DIR");
            let src = Path::new(manifest)
                .join(format!("../{name}/src/lib.rs"));
            std::fs::copy(&src, dir.join("lib.rs")).unwrap();
        }
        build_snapshot_chain(&src_root, &out_dir, None).expect("snapshot chain builds");
        assert!(out_dir.join("liblagom_rt.rlib").exists());

        // stub `lagom_main` (the real one comes from the object) and link the production shim
        let dir = base.join("link");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lagom_shim.rs"),
            format!("{SHIM}\n#[no_mangle]\npub extern \"C\" fn lagom_main() -> i64 {{ 0 }}\n"),
        )
        .unwrap();
        let output = Command::new("rustc")
            .arg(dir.join("lagom_shim.rs"))
            .args(["--edition", "2021"])
            .args(["-C", "extra-filename="])
            .args([
                "--extern",
                &format!("lagom_rt={}", out_dir.join("liblagom_rt.rlib").display()),
            ])
            .args(["-L", &format!("dependency={}", out_dir.display())])
            .arg("-o")
            .arg(dir.join("shim-test"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "shim links against the snapshot chain: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Cross-build snapshot fallback for installed packages.
    #[test]
    fn snapshot_chain_builds_a_cross_target_runtime() {
        let triple = "x86_64-apple-darwin";
        // --print target-libdir succeeds without std installed; check for the std rlib
        let installed = Command::new("rustc")
            .args(["--print", "target-libdir", "--target", triple])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .map(|libdir| {
                std::fs::read_dir(libdir)
                    .map(|entries| {
                        entries.flatten().any(|e| {
                            let name = e.file_name().to_string_lossy().into_owned();
                            name.starts_with("libstd-") && name.ends_with(".rlib")
                        })
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !installed {
            eprintln!("skipping: {triple} std is not installed");
            return;
        }
        let base = std::env::temp_dir().join(format!(
            "lagom-snapshot-cross-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src_root = base.join("src");
        let out_dir = base.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        for name in SNAPSHOT_CHAIN {
            let dir = src_root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = env!("CARGO_MANIFEST_DIR");
            let src = Path::new(manifest).join(format!("../{name}/src/lib.rs"));
            std::fs::copy(&src, dir.join("lib.rs")).unwrap();
        }
        build_snapshot_chain(&src_root, &out_dir, Some(triple)).expect("cross chain builds");
        let rlib = out_dir.join("liblagom_rt.rlib");
        assert!(rlib.exists(), "cross runtime rlib missing");
        let bytes = std::fs::read(&rlib).unwrap();
        assert!(bytes.starts_with(b"!<arch>\n"), "rlib is not an archive");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Runtime source files whose edits invalidate any prebuilt rlib.
fn runtime_sources() -> [PathBuf; 3] {
    let manifest = env!("CARGO_MANIFEST_DIR");
    [
        Path::new(manifest).join("../lagom_rt/src/lib.rs"),
        Path::new(manifest).join("../lagom_mir/src/lib.rs"),
        Path::new(manifest).join("../lagom_batteries/src/lib.rs"),
    ]
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Build the runtime rlib in the matching profile and refresh the bundled copy.
fn build_runtime(
    workspace: &Path,
    profile: &str,
    target_dir: &Path,
    toolchain: &[&str],
) -> Result<(), String> {
    // point CARGO_TARGET_DIR one level up: cargo appends `debug`/`release`
    let parent = target_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| target_dir.to_path_buf());
    let mut cmd = Command::new("cargo");
    cmd.args(toolchain);
    // --message-format=json lists built files; only layout-independent way to find deps rlibs
    cmd.args(["build", "-p", "lagom_rt", "--message-format=json"]);
    if profile == "release" {
        cmd.arg("--release");
    }
    let output = cmd
        .env("CARGO_TARGET_DIR", parent)
        .current_dir(workspace)
        .output()
        .map_err(|e| format!("could not run cargo to build the runtime: {e}"))?;
    if !output.status.success() {
        let tail = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = tail.lines().rev().take(60).collect();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(format!(
            "the Lagom runtime library could not be built (cargo build -p lagom_rt failed):\n{tail}"
        ));
    }
    materialize_deps(target_dir, &output.stdout)?;
    refresh_bundle(workspace, target_dir);
    Ok(())
}

/// Whether `<target_dir>/deps/` already holds the runtime's dependency rlibs.
fn deps_ready(target_dir: &Path) -> bool {
    std::fs::read_dir(target_dir.join("deps"))
        .map(|entries| {
            entries.flatten().any(|e| {
                e.path().extension().is_some_and(|ext| ext == "rlib")
            })
        })
        .unwrap_or(false)
}

/// Copy the runtime's dependency rlibs into `<target_dir>/deps/`.
/// Cargo 1.100 no longer keeps a shared `deps/`: parse its JSON artifact list and flatten the rlibs.
fn materialize_deps(target_dir: &Path, stdout: &[u8]) -> Result<(), String> {
    let deps = target_dir.join("deps");
    std::fs::create_dir_all(&deps).map_err(|e| format!("{}: {e}", deps.display()))?;
    for line in String::from_utf8_lossy(stdout).lines() {
        if !line.contains("\"reason\":\"compiler-artifact\"") {
            continue;
        }
        for path in artifact_filenames(line) {
            let src = Path::new(&path);
            // skip the top-level copy: --extern points at it directly
            if !src.is_file() || src.parent() == Some(target_dir) {
                continue;
            }
            let Some(name) = src.file_name() else {
                continue;
            };
            let dst = deps.join(name);
            let tmp = dst.with_extension("rlib.tmp");
            if std::fs::copy(src, &tmp).is_ok() {
                let _ = std::fs::rename(&tmp, &dst);
            }
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Ok(())
}

fn artifact_filenames(line: &str) -> Vec<String> {
    const KEY: &str = "\"filenames\":[";
    let Some(start) = line.find(KEY) else {
        return Vec::new();
    };
    let bytes = line.as_bytes();
    let mut paths = Vec::new();
    let mut i = start + KEY.len();
    while i < bytes.len() {
        match bytes[i] {
            b']' => break,
            b'"' => {
                let (text, next) = json_string(bytes, i + 1);
                if text.ends_with(".rlib") {
                    paths.push(text);
                }
                i = next;
            }
            _ => i += 1,
        }
    }
    paths
}

/// Decode the JSON string at `i`; returns (text, index after closing quote).
fn json_string(bytes: &[u8], mut i: usize) -> (String, usize) {
    let mut text = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return (text, i + 1),
            b'\\' if i + 1 < bytes.len() => {
                let escaped = bytes[i + 1];
                i += 2;
                match escaped {
                    b'"' => text.push('"'),
                    b'\\' => text.push('\\'),
                    b'/' => text.push('/'),
                    b'n' => text.push('\n'),
                    b't' => text.push('\t'),
                    b'r' => text.push('\r'),
                    b'b' => text.push('\u{8}'),
                    b'f' => text.push('\u{c}'),
                    b'u' if i + 4 <= bytes.len() => {
                        let hex = std::str::from_utf8(&bytes[i..i + 4]).unwrap_or("");
                        if let Some(ch) = u32::from_str_radix(hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                        {
                            text.push(ch);
                        }
                        i += 4;
                    }
                    other => text.push(other as char),
                }
            }
            _ => match std::str::from_utf8(&bytes[i..]).ok().and_then(|s| s.chars().next()) {
                Some(ch) => {
                    text.push(ch);
                    i += ch.len_utf8();
                }
                None => i += 1,
            },
        }
    }
    (text, i)
}

/// Copy a freshly built runtime into the bundle next to this binary (best-effort).
fn refresh_bundle(workspace: &Path, rt_dir: &Path) {
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    else {
        return;
    };
    // never write inside the target tree: racing links mmap the rlib mid-copy
    if exe_dir.starts_with(workspace.join("target")) {
        return;
    }
    let bundle_dir = exe_dir.join("lib/lagom");
    let Ok(_) = std::fs::create_dir_all(bundle_dir.join("deps")) else {
        return;
    };
    // copy to temp then rename, so concurrent readers never see a partial rlib
    let bundle_file = |src: &Path, dst: &Path| {
        let tmp = dst.with_extension("rlib.tmp");
        if std::fs::copy(src, &tmp).is_ok() {
            let _ = std::fs::rename(&tmp, dst);
        }
        let _ = std::fs::remove_file(&tmp);
    };
    bundle_file(&rt_dir.join("liblagom_rt.rlib"), &bundle_dir.join("liblagom_rt.rlib"));
    if let Ok(entries) = std::fs::read_dir(rt_dir.join("deps")) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|e| e == "rlib") {
                bundle_file(&entry.path(), &bundle_dir.join("deps").join(entry.file_name()));
            }
        }
    }
    // stamp the bundle with this rustc; shipped rlibs only link under the same rustc
    if let Some(host) = local_rustc() {
        let _ = std::fs::write(bundle_dir.join(RUSTC_STAMP), host);
    }
}

/// Link a Lagom object into an executable; returns its path.
pub fn link(
    build_dir: &Path,
    object: &[u8],
    out: &Path,
    no_pdb: bool,
    libraries: &[String],
) -> Result<PathBuf, String> {
    link_target(build_dir, object, out, no_pdb, libraries, None)
}

/// Link a Lagom object for `target` (host when None).
pub fn link_target(
    build_dir: &Path,
    object: &[u8],
    out: &Path,
    no_pdb: bool,
    libraries: &[String],
    target: Option<&str>,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(build_dir).map_err(|e| format!("build dir: {e}"))?;
    // -o parent may not exist yet
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }
    let obj_path = build_dir.join("lagom_program.o");
    let shim_path = build_dir.join("lagom_shim.rs");
    std::fs::write(&obj_path, object).map_err(|e| format!("object: {e}"))?;
    std::fs::write(&shim_path, SHIM).map_err(|e| format!("shim: {e}"))?;

    let (rt_rlib, deps_dir) = runtime_rlib_target(target)?;
    // 17.2: link declared C libraries via -l<name>
    let link_args: Vec<String> = libraries
        .iter()
        .flat_map(|lib| ["-C".to_string(), format!("link-arg=-l{lib}")])
        .collect();
    let mut link = Command::new("rustc");
    if let Some(triple) = target {
        link.args(["--target", triple]);
    }
    // cross linkers come from env (LAGOM_TARGET_LINKER, LAGOM_TARGET_LINK_SELF_CONTAINED)
    if let Ok(linker) = std::env::var("LAGOM_TARGET_LINKER") {
        link.args(["-C", &format!("linker={linker}")]);
    }
    if std::env::var("LAGOM_TARGET_LINK_SELF_CONTAINED").is_ok() {
        link.args(["-C", "link-self-contained=yes"]);
    }
    let output = link
        .arg(&shim_path)
        .args(["--edition", "2021"])
        .args(["-C", "extra-filename="])
        .args(["-C", &format!("link-arg={}", obj_path.display())])
        .args(["--extern", &format!("lagom_rt={}", rt_rlib.display())])
        .args(["-L", &format!("dependency={}", deps_dir.display())])
        .args(["-C", "opt-level=2"])
        .args(["-C", "debuginfo=0"])
        .args(&link_args)
        .args(if no_pdb && cfg!(windows) {
            ["-C", "link-arg=/DEBUG:NONE"].as_slice()
        } else {
            &[][..]
        })
        .arg("-o")
        .arg(out)
        .output()
        .map_err(|e| format!("running rustc: {e} — is the Rust toolchain on PATH?"))?;
    if !output.status.success() {
        // surface rustc's last lines: E0514 (rlib version) and E0460 (stale metadata) are the real reason
        let tail = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = tail.lines().rev().take(60).collect();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(format!(
            "linking the runtime failed (rustc exited with an error):\n{tail}\
             \nIf this says the runtime was built by a different version of \
             rustc, delete the bundled `lib/lagom` directory's `built` folder \
             (or reinstall the package) and run again — the runtime rebuilds \
             for your toolchain. `LAGOM_RT_LIB` overrides the runtime rlib."
        ));
    }
    Ok(out.to_path_buf())
}

fn export_struct_c_name(name: &str) -> String {
    lagom_lir::c_export_struct_symbol(name)
}

fn c_field_type(kind: lagom_lir::LirFieldKind) -> &'static str {
    use lagom_lir::LirFieldKind::*;
    match kind {
        Unsigned(8) => "uint8_t",
        Unsigned(16) => "uint16_t",
        Unsigned(32) => "uint32_t",
        Unsigned(_) => "uint64_t",
        Signed(8) => "int8_t",
        Signed(16) => "int16_t",
        Signed(32) => "int32_t",
        Signed(_) => "int64_t",
        Decimal(32) => "float",
        Decimal(_) => "double",
    }
}

fn rust_field_type(kind: lagom_lir::LirFieldKind) -> &'static str {
    use lagom_lir::LirFieldKind::*;
    match kind {
        Unsigned(8) => "u8",
        Unsigned(16) => "u16",
        Unsigned(32) => "u32",
        Unsigned(_) => "u64",
        Signed(8) => "i8",
        Signed(16) => "i16",
        Signed(32) => "i32",
        Signed(_) => "i64",
        Decimal(32) => "f32",
        Decimal(_) => "f64",
    }
}

fn c_identifier(raw: &str, fallback: String) -> String {
    lagom_lir::c_identifier(raw, &fallback)
}

fn export_c_type(abi: lagom_lir::ExportAbi, structs: &[lagom_lir::LirExportStruct], param: bool) -> String {
    match abi {
        lagom_lir::ExportAbi::Struct(i) => export_struct_c_name(&structs[i].name),
        other => other.c_type(param).to_string(),
    }
}

fn export_struct_natural_align(layout: &lagom_lir::LirExportStruct) -> i64 {
    layout.fields.iter().map(|f| f.size).max().unwrap_or(1).max(1)
}

pub fn c_header(
    stem: &str,
    exports: &[lagom_lir::LirExport],
    export_structs: &[lagom_lir::LirExportStruct],
) -> String {
    let guard: String = format!("LAGOM_{stem}_H")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect();
    let mut out = String::new();
    out.push_str("/* Generated by `lagom build --library`. Do not edit. */\n");
    out.push_str(&format!("#ifndef {guard}\n#define {guard}\n\n"));
    out.push_str("#include <stdint.h>\n\n");
    if export_structs.iter().any(|s| s.align > export_struct_natural_align(s) && s.packed.is_none()) {
        out.push_str("#if defined(_MSC_VER)\n#define LAGOM_ALIGNED(n) __declspec(align(n))\n#else\n#define LAGOM_ALIGNED(n) __attribute__((aligned(n)))\n#endif\n\n");
    }
    for layout in export_structs {
        let cname = export_struct_c_name(&layout.name);
        if let Some(p) = layout.packed {
            out.push_str(&format!("#pragma pack(push, {p})\n"));
        }
        let attr = if layout.packed.is_none() && layout.align > export_struct_natural_align(layout) {
            format!("LAGOM_ALIGNED({}) ", layout.align)
        } else {
            String::new()
        };
        out.push_str(&format!("typedef struct {attr}{cname} {{\n"));
        // Fields use C's natural alignment (or the pack/align clauses above), so
        // the compiler derives the same offsets as sema's checked layout without
        // synthetic pad members that would surprise aggregate initializers.
        for (j, field) in layout.fields.iter().enumerate() {
            let fname = c_identifier(&field.name, format!("f{j}"));
            out.push_str(&format!("    {} {};\n", c_field_type(field.kind), fname));
        }
        out.push_str(&format!("}} {cname};\n\n"));
        if layout.packed.is_some() {
            out.push_str("#pragma pack(pop)\n\n");
        }
    }
    out.push_str("#ifdef __cplusplus\nextern \"C\" {\n#endif\n\n");
    for ex in exports {
        let params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ty = export_c_type(*p, export_structs, true);
                let sep = if ty.ends_with('*') { "" } else { " " };
                format!("{ty}{sep}p{i}")
            })
            .collect();
        // strict prototype: `f()` means unspecified args, not zero args
        let params = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };
        let ret = export_c_type(ex.ret, export_structs, false);
        let sep = if ret.ends_with('*') { "" } else { " " };
        out.push_str(&format!(
            "{ret}{sep}{symbol}({params});\n",
            symbol = ex.symbol,
        ));
    }
    out.push_str("\n/* Release a string returned by this library. */\n");
    out.push_str("void lagom_free_string(char *s);\n");
    out.push_str("\n#ifdef __cplusplus\n}\n#endif\n\n");
    out.push_str(&format!("#endif /* {guard} */\n"));
    out
}

pub fn library_extension(target: Option<&str>) -> &'static str {
    let windows = target.map(|t| t.contains("windows"));
    let apple = target.map(|t| t.contains("apple"));
    match (windows, apple) {
        (Some(true), _) => "dll",
        (_, Some(true)) => "dylib",
        (None, None) => {
            if cfg!(windows) {
                "dll"
            } else if cfg!(target_os = "macos") {
                "dylib"
            } else {
                "so"
            }
        }
        _ => "so",
    }
}

/// Rust shim: re-exports C wrappers under their public names plus the owned-string release fn.
fn library_shim(exports: &[lagom_lir::LirExport], export_structs: &[lagom_lir::LirExportStruct]) -> String {
    let mut out = String::from("/* Generated by `lagom build --library`. */\n");
    let rust_ty = |abi: lagom_lir::ExportAbi, param: bool| match abi {
        lagom_lir::ExportAbi::Number => "i64".to_string(),
        lagom_lir::ExportAbi::Decimal => "f64".to_string(),
        lagom_lir::ExportAbi::Text if param => "*const std::os::raw::c_char".to_string(),
        lagom_lir::ExportAbi::Text => "*mut std::os::raw::c_char".to_string(),
        lagom_lir::ExportAbi::Struct(i) => export_struct_c_name(&export_structs[i].name),
    };
    for layout in export_structs {
        let cname = export_struct_c_name(&layout.name);
        let natural = export_struct_natural_align(layout);
        let repr = match (layout.packed, layout.align > natural) {
            (Some(1), _) => "C, packed".to_string(),
            (Some(p), _) => format!("C, packed({p})"),
            (None, true) => format!("C, align({})", layout.align),
            (None, false) => "C".to_string(),
        };
        out.push_str(&format!("#[allow(dead_code)]\n#[repr({repr})]\npub struct {cname} {{\n"));
        // `repr(C)` plus pack/align reproduces the checked layout natively.
        for (j, field) in layout.fields.iter().enumerate() {
            out.push_str(&format!("    pub f{j}: {},\n", rust_field_type(field.kind)));
        }
        out.push_str("}\n\n");
    }
    for (i, ex) in exports.iter().enumerate() {
        let extern_params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(n, p)| {
                let ty = match p {
                    lagom_lir::ExportAbi::Struct(ix) => {
                        format!("*const {}", export_struct_c_name(&export_structs[*ix].name))
                    }
                    other => rust_ty(*other, true),
                };
                format!("p{n}: {ty}")
            })
            .collect();
        let ret_struct_name = match ex.ret {
            lagom_lir::ExportAbi::Struct(ix) => Some(export_struct_c_name(&export_structs[ix].name)),
            _ => None,
        };
        if let Some(cname) = &ret_struct_name {
            let mut ep = extern_params.clone();
            ep.push(format!("out: *mut {cname}"));
            out.push_str(&format!(
                "extern \"C\" {{ fn lagom_c_export_{i}({}); }}\n",
                ep.join(", ")
            ));
        } else {
            out.push_str(&format!(
                "extern \"C\" {{ fn lagom_c_export_{i}({}) -> {}; }}\n",
                extern_params.join(", "),
                rust_ty(ex.ret, false)
            ));
        }
        let params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(n, p)| format!("p{n}: {}", rust_ty(*p, true)))
            .collect();
        let args: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(n, p)| match p {
                lagom_lir::ExportAbi::Struct(ix) => {
                    format!("&p{n} as *const {}", export_struct_c_name(&export_structs[*ix].name))
                }
                _ => format!("p{n}"),
            })
            .collect();
        if let Some(cname) = &ret_struct_name {
            let mut call_args = args.clone();
            call_args.push("out.as_mut_ptr()".to_string());
            out.push_str(&format!(
                "#[export_name = \"{symbol}\"]\npub extern \"C\" fn __lagom_export_{i}({params}) -> {cname} {{\n    let mut out = std::mem::MaybeUninit::<{cname}>::uninit();\n    unsafe {{ lagom_c_export_{i}({args}); }}\n    unsafe {{ out.assume_init() }}\n}}\n",
                symbol = ex.symbol,
                params = params.join(", "),
                args = call_args.join(", ")
            ));
        } else {
            out.push_str(&format!(
                "#[export_name = \"{symbol}\"]\npub extern \"C\" fn __lagom_export_{i}({params}) -> {ret} {{\n    unsafe {{ lagom_c_export_{i}({args}) }}\n}}\n",
                symbol = ex.symbol,
                params = params.join(", "),
                ret = rust_ty(ex.ret, false),
                args = args.join(", ")
            ));
        }
    }
    // force-link lagom_rt: the object is a raw link-arg, so it needs a Rust-side ref
    out.push_str(
        "#[no_mangle]\npub unsafe extern \"C\" fn lagom_free_string(s: *mut std::os::raw::c_char) {\n    lagom_rt::rt_cstring_free(s as i64);\n}\n",
    );
    out
}

pub struct LibraryArtifact {
    pub library: PathBuf,
    pub header: PathBuf,
}

pub fn build_library(src: &str, out: &Path, dev: bool, no_pdb: bool) -> Result<LibraryArtifact, FrontendError> {
    build_library_target(src, out, dev, no_pdb, None)
}

pub fn build_library_target(
    src: &str,
    out: &Path,
    dev: bool,
    no_pdb: bool,
    target: Option<&str>,
) -> Result<LibraryArtifact, FrontendError> {
    let compiled = compile_object_target(src, dev, no_pdb, target)?;
    if compiled.exports.is_empty() {
        return Err(FrontendError::Tool(
            "this program has no `export function` declaration, so the library would expose nothing.\n\nMark each C entry point with `export function` (17.3), or build an executable."
                .to_string(),
        ));
    }
    let stem = out
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lagom_library")
        .to_string();
    let header = out.with_extension("h");
    // stage header and publish only after the link succeeds
    let temp_header = out.with_extension("h.tmp");
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| FrontendError::Tool(format!("{}: {e}", parent.display())))?;
        }
    }
    std::fs::write(&temp_header, c_header(&stem, &compiled.exports, &compiled.export_structs))
        .map_err(|e| FrontendError::Tool(format!("writing {}: {e}", temp_header.display())))?;
    let file_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lagom_library")
        .to_string();
    // link to a staged path; failed rebuilds keep the old artifact
    let temp_library = out.with_file_name(format!(".{file_name}.tmp"));
    let dir = NativeBuild::new(&stem)
        .map_err(|e| FrontendError::Tool(format!("preparing the build: {e}")))?;
    let object = compiled.object;
    let libraries = compiled.link_libraries.clone();
    let shim = library_shim(&compiled.exports, &compiled.export_structs);
    if let Err(e) = link_library(
        &dir.dir,
        &object,
        &shim,
        &temp_library,
        &file_name,
        no_pdb,
        &libraries,
        target,
    ) {
        remove_staged_artifact(&temp_header);
        remove_staged_artifact(&temp_library);
        return Err(FrontendError::Tool(e));
    }
    if let Err(e) = replace_file(&temp_library, out) {
        remove_staged_artifact(&temp_header);
        remove_staged_artifact(&temp_library);
        return Err(FrontendError::Tool(format!(
            "installing the library at {}: {e}",
            out.display()
        )));
    }
    if let Err(e) = std::fs::rename(&temp_header, &header) {
        let _ = std::fs::remove_file(&temp_header);
        let _ = std::fs::remove_file(out);
        return Err(FrontendError::Tool(format!(
            "installing the header at {}: {e}",
            header.display()
        )));
    }
    Ok(LibraryArtifact { library: out.to_path_buf(), header })
}

fn link_library(
    build_dir: &Path,
    object: &[u8],
    shim: &str,
    out: &Path,
    install_name: &str,
    no_pdb: bool,
    libraries: &[String],
    target: Option<&str>,
) -> Result<(), String> {
    std::fs::create_dir_all(build_dir).map_err(|e| format!("build dir: {e}"))?;
    let obj_path = build_dir.join("lagom_program.o");
    let shim_path = build_dir.join("lagom_library.rs");
    std::fs::write(&obj_path, object).map_err(|e| format!("object: {e}"))?;
    std::fs::write(&shim_path, shim).map_err(|e| format!("shim: {e}"))?;

    let (rt_rlib, deps_dir) = runtime_rlib_target(target)?;
    // 17.2/17.3: C libraries must be on the shared library's link line too
    let link_args: Vec<String> = libraries
        .iter()
        .flat_map(|lib| ["-C".to_string(), format!("link-arg=-l{lib}")])
        .collect();
    let mut cmd = Command::new("rustc");
    if let Some(triple) = target {
        cmd.args(["--target", triple]);
    }
    if let Ok(linker) = std::env::var("LAGOM_TARGET_LINKER") {
        cmd.args(["-C", &format!("linker={linker}")]);
    }
    if std::env::var("LAGOM_TARGET_LINK_SELF_CONTAINED").is_ok() {
        cmd.args(["-C", "link-self-contained=yes"]);
    }
    // empty on Windows (DLLs record no identity)
    // Vec, not ["", ""]: rustc treats an empty arg as another input file
    let identity: Vec<String> = library_identity(target, install_name)
        .map(|id| vec!["-C".to_string(), format!("link-arg={id}")])
        .unwrap_or_default();
    let output = cmd
        .arg(&shim_path)
        .args(["--edition", "2021"])
        .args(["--crate-type", "cdylib"])
        .args(["-C", "extra-filename="])
        .args(["-C", &format!("link-arg={}", obj_path.display())])
        .args(["--extern", &format!("lagom_rt={}", rt_rlib.display())])
        .args(["-L", &format!("dependency={}", deps_dir.display())])
        .args(["-C", "opt-level=2"])
        .args(["-C", "debuginfo=0"])
        .args(&link_args)
        .args(&identity)
        .args(if no_pdb && cfg!(windows) {
            ["-C", "link-arg=/DEBUG:NONE"].as_slice()
        } else {
            &[][..]
        })
        .arg("-o")
        .arg(out)
        .output()
        .map_err(|e| format!("running rustc: {e} - is the Rust toolchain on PATH?"))?;
    if output.status.success() {
        return Ok(());
    }
    let tail = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = tail.lines().rev().take(60).collect();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    Err(format!(
        "packaging the library failed (rustc exited with an error):\n{tail}"
    ))
}

/// Shared-library identity (soname/install_name); empty on Windows.
fn library_identity(target: Option<&str>, file_name: &str) -> Option<String> {
    let apple = target
        .map(|t| t.contains("apple"))
        .unwrap_or(cfg!(target_os = "macos"));
    let linux = target
        .map(|t| t.contains("linux"))
        .unwrap_or(cfg!(target_os = "linux"));
    if apple {
        Some(format!("-Wl,-install_name,@rpath/{file_name}"))
    } else if linux {
        Some(format!("-Wl,-soname,{file_name}"))
    } else {
        None
    }
}

/// Unix rename replaces atomically; Windows needs the old file removed first.
fn replace_file(temp: &Path, final_path: &Path) -> std::io::Result<()> {
    match std::fs::rename(temp, final_path) {
        Ok(()) => Ok(()),
        Err(_) if cfg!(windows) && final_path.exists() => {
            std::fs::remove_file(final_path)?;
            std::fs::rename(temp, final_path)
        }
        Err(e) => Err(e),
    }
}

/// Remove a staged output and sidecars rustc wrote beside it.
fn remove_staged_artifact(path: &Path) {
    let _ = std::fs::remove_file(path);
    let (Some(dir), Some(name)) = (
        path.parent(),
        path.file_name().and_then(|n| n.to_str()),
    ) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(name))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Prepared native build: object plus scratch dir (removed on Drop).
pub struct NativeBuild {
    pub dir: PathBuf,
}

impl NativeBuild {
    /// Unique scratch dir: counter + pid; the pid salt stops racing builds sharing an exe.
    pub fn new(label: &str) -> Result<NativeBuild, String> {
        static BUILD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = BUILD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = base.join(format!(
            "lagom-build-{label}-{}-{unique}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).map_err(|e| format!("temp dir: {e}"))?;
        Ok(NativeBuild { dir })
    }
}

impl Drop for NativeBuild {
    fn drop(&mut self) {
        // best-effort cleanup
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Build a native executable from Lagom source; returns its path.
/// `no_pdb` drops debug info (default true).
pub fn build_native(src: &str, out: &Path, dev: bool, no_pdb: bool) -> Result<PathBuf, FrontendError> {
    build_native_target(src, out, dev, no_pdb, None)
}

/// Build an executable for `target`; its runtime and std must be installed.
pub fn build_native_target(
    src: &str,
    out: &Path,
    dev: bool,
    no_pdb: bool,
    target: Option<&str>,
) -> Result<PathBuf, FrontendError> {
    let compiled = compile_object_target(src, dev, no_pdb, target)?;
    let object = compiled.object;
    let libraries = compiled.link_libraries.clone();
    let label = out
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("program")
        .to_string();
    let dir = NativeBuild::new(&label)
        .map_err(|e| FrontendError::Tool(format!("preparing the build: {e}")))?;
    link_target(&dir.dir, &object, out, no_pdb, &libraries, target)
        .map_err(FrontendError::Tool)
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use lagom_lir::{ExportAbi, LirExport};

    fn unique_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lagom_driver_native_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn sample_exports() -> Vec<LirExport> {
        vec![
            LirExport {
                function: "add".into(),
                symbol: "lagom_add".into(),
                params: vec![ExportAbi::Number, ExportAbi::Number],
                ret: ExportAbi::Number,
            },
            LirExport {
                function: "scale".into(),
                symbol: "lagom_scale".into(),
                params: vec![ExportAbi::Decimal],
                ret: ExportAbi::Decimal,
            },
            LirExport {
                function: "shout".into(),
                symbol: "lagom_shout".into(),
                params: vec![ExportAbi::Text],
                ret: ExportAbi::Text,
            },
            LirExport {
                function: "zero".into(),
                symbol: "lagom_zero".into(),
                params: vec![],
                ret: ExportAbi::Text,
            },
        ]
    }

    // object emission (no linker or runtime)

    #[test]
    fn compile_object_reports_a_script_entry() {
        let compiled = compile_object("say 1\n", true, true).expect("compile");
        assert!(!compiled.object.is_empty());
        assert!(compiled.has_entry);
        assert_eq!(compiled.test_count, 0);
        assert!(compiled.link_libraries.is_empty());
        assert!(compiled.exports.is_empty());
    }

    #[test]
    fn compile_object_reports_a_library_without_entry() {
        let src = "function one\n    returns a number\n    gives back 1\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert!(!compiled.object.is_empty());
        assert!(!compiled.has_entry);
        assert_eq!(compiled.test_count, 0);
    }

    #[test]
    fn compile_object_counts_tests_and_marks_test_only_programs() {
        let src = "test \"a\"\n    check that 1 is equal to 1\ntest \"b\"\n    check that 2 is equal to 2\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert!(!compiled.has_entry);
        assert_eq!(compiled.test_count, 2);
    }

    #[test]
    fn compile_object_dev_and_release_objects_differ() {
        let src = "function double\n    takes number called n\n    returns a number\n    gives back n times 2\n\nsay double 3\n";
        let dev = compile_object(src, true, true).expect("dev");
        let release = compile_object(src, false, true).expect("release");
        assert!(!dev.object.is_empty() && !release.object.is_empty());
        assert_ne!(dev.object, release.object, "dev instrumentation must change the object");
    }

    #[test]
    fn compile_object_reports_exports_in_declaration_order() {
        let src = "export function lagom add\n    takes a C number called a\n    takes a C number called b\n    returns a C number\n    gives back a plus b\n\nexport function lagom answer\n    returns a C number\n    gives back 42\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert_eq!(compiled.exports.len(), 2);
        assert_eq!(compiled.exports[0].symbol, "lagom_add");
        assert_eq!(compiled.exports[0].params, vec![ExportAbi::Number, ExportAbi::Number]);
        assert_eq!(compiled.exports[0].ret, ExportAbi::Number);
        assert_eq!(compiled.exports[1].symbol, "lagom_answer");
        assert!(compiled.exports[1].params.is_empty());
        assert_eq!(compiled.exports[1].ret, ExportAbi::Number);
    }

    #[test]
    fn compile_object_reports_sorted_deduplicated_link_libraries() {
        let src = "from the C library \"libsqlite3\"\n    function sqlite version\n        is called \"sqlite3_libversion_number\"\n        returns a C number\n\nfrom the C library \"libm\"\n    function m floor\n        is called \"floor\"\n        takes a C decimal called x\n        returns a C decimal\n\nfrom the C library \"libc\"\n    function c absolute\n        is called \"labs\"\n        takes a C number called n\n        returns a C number\n\nunsafe because reading the library identity\n    say sqlite version\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert_eq!(compiled.link_libraries, vec!["c", "m", "sqlite3"]);
    }

    #[test]
    fn compile_object_omits_libraries_when_no_foreign_call_happens() {
        let src = "from the C library \"libm\"\n    function m floor\n        is called \"floor\"\n        takes a C decimal called x\n        returns a C decimal\n\nsay 1\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert!(compiled.link_libraries.is_empty(), "{:?}", compiled.link_libraries);
    }

    #[test]
    fn compile_object_keeps_library_names_without_the_lib_prefix() {
        let src = "from the C library \"z\"\n    function z version\n        is called \"zlibVersion\"\n        returns a C string\n\nunsafe because reading the zlib version\n    say z version\n";
        let compiled = compile_object(src, true, true).expect("compile");
        assert_eq!(compiled.link_libraries, vec!["z"]);
    }

    #[test]
    fn compile_object_rejects_invalid_source() {
        let err = compile_object("say 'hi'\n", true, true).err().expect("expected error");
        assert!(matches!(err, FrontendError::Diagnostics(_)), "{err:?}");
        let err = compile_object("say mystery\n", true, true).err().expect("expected error");
        assert!(matches!(err, FrontendError::Diagnostics(_)), "{err:?}");
    }

    #[test]
    fn compile_object_rejects_a_malformed_target_triple() {
        let err = compile_object_target("say 1\n", true, true, Some("not a triple"))
            .err()
            .expect("malformed target must fail");
        match err {
            FrontendError::Internal { stage, message } => {
                assert_eq!(stage, "codegen");
                assert!(message.contains("not a target triple"), "{message}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
    }

    #[test]
    fn compile_object_rejects_aarch64_windows() {
        let err = compile_object_target("say 1\n", true, true, Some("aarch64-pc-windows-msvc"))
            .err()
            .expect("aarch64 windows must be refused");
        match err {
            FrontendError::Internal { stage, message } => {
                assert_eq!(stage, "codegen");
                assert!(message.contains("AArch64 Windows"), "{message}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
    }

    #[test]
    fn compile_object_emits_for_several_known_targets() {
        for triple in [
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "riscv64gc-unknown-linux-gnu",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
        ] {
            let compiled = compile_object_target("say 1\n", true, true, Some(triple))
                .unwrap_or_else(|e| panic!("compile for {triple}: {e:?}"));
            assert!(!compiled.object.is_empty(), "{triple}");
            assert!(compiled.has_entry, "{triple}");
        }
    }

    // C header

    #[test]
    fn c_header_renders_every_abi_prototype_and_guard() {
        let header = c_header("my lib-v1.2", &sample_exports(), &[]);
        assert!(header.starts_with("/* Generated by `lagom build --library`. Do not edit. */\n"));
        assert!(header.contains("#ifndef LAGOM_MY_LIB_V1_2_H\n#define LAGOM_MY_LIB_V1_2_H\n"));
        assert!(header.contains("#include <stdint.h>\n"));
        assert!(header.contains("#ifdef __cplusplus\nextern \"C\" {\n#endif\n"));
        assert!(header.contains("int64_t lagom_add(int64_t p0, int64_t p1);\n"), "{header}");
        assert!(header.contains("double lagom_scale(double p0);\n"), "{header}");
        assert!(header.contains("char *lagom_shout(const char *p0);\n"), "{header}");
        assert!(header.contains("char *lagom_zero(void);\n"), "{header}");
        assert!(header.contains("void lagom_free_string(char *s);\n"), "{header}");
        assert!(header.contains("#ifdef __cplusplus\n}\n#endif\n"));
        assert!(header.ends_with("#endif /* LAGOM_MY_LIB_V1_2_H */\n"));
    }

    #[test]
    fn c_header_with_no_exports_has_only_the_preamble_and_free() {
        let header = c_header("empty", &[], &[]);
        assert!(header.contains("#ifndef LAGOM_EMPTY_H\n#define LAGOM_EMPTY_H\n"));
        assert!(header.contains("void lagom_free_string(char *s);\n"));
        assert!(!header.contains("int64_t"), "{header}");
        assert!(!header.contains("double "), "{header}");
        assert!(header.ends_with("#endif /* LAGOM_EMPTY_H */\n"));
    }

    #[test]
    fn c_header_sanitizes_every_non_alphanumeric_guard_character() {
        let header = c_header("a.b-c d/e", &[], &[]);
        assert!(header.contains("LAGOM_A_B_C_D_E_H"), "{header}");
    }

    // library helpers

    #[test]
    fn library_extension_uses_each_platform_convention() {
        assert_eq!(library_extension(Some("x86_64-pc-windows-msvc")), "dll");
        assert_eq!(library_extension(Some("x86_64-pc-windows-gnu")), "dll");
        assert_eq!(library_extension(Some("aarch64-apple-darwin")), "dylib");
        assert_eq!(library_extension(Some("x86_64-apple-darwin")), "dylib");
        assert_eq!(library_extension(Some("x86_64-unknown-linux-gnu")), "so");
        assert_eq!(library_extension(Some("aarch64-unknown-linux-musl")), "so");
        let host = if cfg!(windows) { "dll" } else if cfg!(target_os = "macos") { "dylib" } else { "so" };
        assert_eq!(library_extension(None), host);
    }

    #[test]
    fn library_identity_sets_install_name_or_soname() {
        assert_eq!(
            library_identity(Some("aarch64-apple-darwin"), "libx.dylib"),
            Some("-Wl,-install_name,@rpath/libx.dylib".into())
        );
        assert_eq!(
            library_identity(Some("x86_64-unknown-linux-gnu"), "libx.so"),
            Some("-Wl,-soname,libx.so".into())
        );
        assert_eq!(library_identity(Some("x86_64-pc-windows-msvc"), "x.dll"), None);
        let host = if cfg!(target_os = "macos") {
            Some("-Wl,-install_name,@rpath/libh.dylib".to_string())
        } else if cfg!(target_os = "linux") {
            Some("-Wl,-soname,libh.so".to_string())
        } else {
            None
        };
        assert_eq!(library_identity(None, if cfg!(target_os = "macos") { "libh.dylib" } else { "libh.so" }), host);
    }

    #[test]
    fn library_shim_maps_every_abi_and_exports_the_symbol_names() {
        let shim = library_shim(&sample_exports(), &[]);
        assert!(shim.starts_with("/* Generated by `lagom build --library`. */\n"));
        assert!(shim.contains("extern \"C\" { fn lagom_c_export_0(p0: i64, p1: i64) -> i64; }"), "{shim}");
        assert!(shim.contains("#[export_name = \"lagom_add\"]"), "{shim}");
        assert!(shim.contains("pub extern \"C\" fn __lagom_export_0(p0: i64, p1: i64) -> i64 {\n    unsafe { lagom_c_export_0(p0, p1) }\n}"), "{shim}");
        assert!(shim.contains("fn lagom_c_export_1(p0: f64) -> f64;"));
        assert!(shim.contains("fn lagom_c_export_2(p0: *const std::os::raw::c_char) -> *mut std::os::raw::c_char;"));
        assert!(shim.contains("pub extern \"C\" fn __lagom_export_3() -> *mut std::os::raw::c_char"), "{shim}");
        assert!(shim.contains("pub unsafe extern \"C\" fn lagom_free_string(s: *mut std::os::raw::c_char)"), "{shim}");
        assert!(shim.contains("lagom_rt::rt_cstring_free(s as i64);"), "{shim}");
        assert!(shim.contains("#[export_name = \"lagom_shout\"]"), "{shim}");
    }

    #[test]
    fn library_shim_with_no_exports_still_provides_free_string() {
        let shim = library_shim(&[], &[]);
        assert!(!shim.contains("lagom_c_export_"), "{shim}");
        assert!(shim.contains("lagom_free_string"), "{shim}");
    }

    #[test]
    fn build_library_without_exports_refuses_before_linking() {
        let dir = unique_dir("noexports");
        let out = dir.join("libnothing.so");
        let err = build_library("say \"hi\"\n", &out, true, true).err().expect("expected error");
        match err {
            FrontendError::Tool(message) => {
                assert!(message.contains("no `export function`"), "{message}");
            }
            other => panic!("expected Tool error, got {other:?}"),
        }
        assert!(!out.exists());
        assert!(!out.with_extension("h").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_library_reports_source_errors_before_linking() {
        let dir = unique_dir("badsrc");
        let out = dir.join("libbad.so");
        let err = build_library("say 'hi'\n", &out, true, true).err().expect("expected error");
        assert!(matches!(err, FrontendError::Diagnostics(_)), "{err:?}");
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // cargo JSON and runtime deps

    #[test]
    fn artifact_filenames_extracts_only_rlib_paths() {
        let line = r#"{"reason":"compiler-artifact","filenames":["/a/libx.rlib","/a/libx.rmeta","/a/liby.so","/a/libz.rlib"]}"#;
        assert_eq!(artifact_filenames(line), vec!["/a/libx.rlib", "/a/libz.rlib"]);
        assert!(artifact_filenames("not json").is_empty());
        assert!(artifact_filenames(r#"{"filenames":[]}"#).is_empty());
        assert!(artifact_filenames(r#"{"filenames":["/a/one.rmeta"]}"#).is_empty());
        assert_eq!(artifact_filenames(r#"{"filenames":["/a/one.rlib""#), vec!["/a/one.rlib"]);
        let escaped = r#"{"filenames":["/a/we\"ird.rlib"]}"#;
        assert_eq!(artifact_filenames(escaped), vec![r#"/a/we"ird.rlib"#]);
    }

    #[test]
    fn json_string_decodes_escapes_and_advances_past_the_closing_quote() {
        let (s, next) = json_string(b"a\\\"b\\\\c\\/d\\ne\\tf\\rg\\bh\\fi\"rest", 0);
        assert_eq!(s, "a\"b\\c/d\ne\tf\rg\u{8}h\u{c}i");
        assert_eq!(&b"a\\\"b\\\\c\\/d\\ne\\tf\\rg\\bh\\fi\"rest"[next..], b"rest");
    }

    #[test]
    fn json_string_decodes_unicode_escapes_and_utf8() {
        let (s, next) = json_string(b"\\u0041\\u00e9\\u20ac\"", 0);
        assert_eq!(s, "A\u{e9}\u{20ac}");
        assert_eq!(next, b"\\u0041\\u00e9\\u20ac\"".len());
        let (s, next) = json_string("caf\u{e9}\"".as_bytes(), 0);
        assert_eq!(s, "caf\u{e9}");
        assert_eq!(next, "caf\u{e9}\"".len());
    }

    #[test]
    fn json_string_handles_unknown_truncated_and_unterminated_inputs() {
        assert_eq!(json_string(b"\\q\"", 0).0, "q");
        assert_eq!(json_string(b"\\uZZZZ\"", 0).0, "");
        assert_eq!(json_string(b"abc\"", 0), ("abc".to_string(), 4));
        assert_eq!(json_string(b"\\u12", 0), ("u12".to_string(), 4));
        assert_eq!(json_string(b"\\u12\"", 0), ("u12".to_string(), 5));
        assert_eq!(json_string(b"abc", 0), ("abc".to_string(), 3));
        assert_eq!(json_string(b"abc\\", 0), ("abc\\".to_string(), 4));
        assert_eq!(json_string(b"\"", 0), (String::new(), 1));
    }

    #[test]
    fn deps_ready_needs_at_least_one_rlib_in_deps() {
        let dir = unique_dir("depsready");
        assert!(!deps_ready(&dir), "no deps dir yet");
        std::fs::create_dir_all(dir.join("deps")).unwrap();
        assert!(!deps_ready(&dir), "empty deps dir");
        std::fs::write(dir.join("deps/notes.txt"), "x").unwrap();
        assert!(!deps_ready(&dir), "non-rlib does not count");
        std::fs::write(dir.join("deps/libdep.rlib"), "x").unwrap();
        assert!(deps_ready(&dir), "an rlib makes deps ready");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn materialize_deps_copies_runtime_dependency_rlibs() {
        let dir = unique_dir("materialize");
        let target = dir.join("target");
        let src = dir.join("produced");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        let rlib_a = src.join("liblagom_mir-abc.rlib");
        let rlib_b = src.join("liblagom_sema-def.rlib");
        let rmeta = src.join("liblagom_mir-abc.rmeta");
        let uplift = target.join("liblagom_rt.rlib");
        std::fs::write(&rlib_a, "a").unwrap();
        std::fs::write(&rlib_b, "b").unwrap();
        std::fs::write(&rmeta, "m").unwrap();
        std::fs::write(&uplift, "u").unwrap();
        let missing = src.join("libgone.rlib");
        let stdout = format!(
            "warning: ignored line\n{{\"reason\":\"compiler-artifact\",\"filenames\":[\"{}\",\"{}\",\"{}\",\"{}\",\"{}\"]}}\n",
            rlib_a.display(),
            rlib_b.display(),
            rmeta.display(),
            uplift.display(),
            missing.display()
        );
        materialize_deps(&target, stdout.as_bytes()).expect("materialize");
        let deps = target.join("deps");
        assert_eq!(std::fs::read_to_string(deps.join("liblagom_mir-abc.rlib")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(deps.join("liblagom_sema-def.rlib")).unwrap(), "b");
        assert!(!deps.join("liblagom_mir-abc.rmeta").exists(), ".rmeta files are not copied");
        assert!(!deps.join("liblagom_rt.rlib").exists(), "the uplifted top-level copy is skipped");
        assert!(!deps.join("libgone.rlib").exists(), "missing files are skipped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn materialize_deps_reports_a_blocked_deps_path() {
        let dir = unique_dir("materialize_err");
        std::fs::write(dir.join("deps"), "a file, not a directory").unwrap();
        let err = materialize_deps(&dir, b"").unwrap_err();
        assert!(err.contains("deps"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_staged_artifact_removes_the_file_and_its_sidecars() {
        let dir = unique_dir("staged");
        std::fs::write(dir.join("lib.tmp"), "x").unwrap();
        std::fs::write(dir.join("lib.tmp.1"), "x").unwrap();
        std::fs::write(dir.join("lib.tmpfoo"), "x").unwrap();
        std::fs::write(dir.join("keep.txt"), "k").unwrap();
        remove_staged_artifact(&dir.join("lib.tmp"));
        assert!(!dir.join("lib.tmp").exists());
        assert!(!dir.join("lib.tmp.1").exists());
        assert!(!dir.join("lib.tmpfoo").exists());
        assert!(dir.join("keep.txt").exists(), "unrelated files stay");
        remove_staged_artifact(&dir.join("absent.tmp"));
        assert!(dir.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_file_swaps_in_the_temp_file_atomically_enough() {
        let dir = unique_dir("replace");
        let temp = dir.join("new.tmp");
        let final_path = dir.join("final.bin");
        std::fs::write(&temp, "new").unwrap();
        std::fs::write(&final_path, "old").unwrap();
        replace_file(&temp, &final_path).expect("replace existing");
        assert_eq!(std::fs::read_to_string(&final_path).unwrap(), "new");
        assert!(!temp.exists());
        std::fs::write(&temp, "fresh").unwrap();
        let fresh = dir.join("fresh.bin");
        replace_file(&temp, &fresh).expect("replace missing");
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "fresh");
        assert!(replace_file(&dir.join("missing.tmp"), &final_path).is_err());
        assert_eq!(std::fs::read_to_string(&final_path).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_build_directory_is_unique_and_cleaned_up_on_drop() {
        let a = NativeBuild::new("coverage").expect("a");
        let b = NativeBuild::new("coverage").expect("b");
        assert_ne!(a.dir, b.dir);
        assert!(a.dir.is_dir() && b.dir.is_dir());
        let (da, db) = (a.dir.clone(), b.dir.clone());
        drop(a);
        assert!(!da.exists(), "drop removes the scratch dir");
        assert!(db.exists(), "the other build still owns its dir");
        drop(b);
        assert!(!db.exists());
    }

    #[test]
    fn runtime_sources_point_at_the_three_runtime_crates() {
        let sources = runtime_sources();
        assert_eq!(sources.len(), 3);
        assert!(sources.iter().all(|p| p.is_file()), "{sources:?}");
        assert!(sources[0].ends_with("lagom_rt/src/lib.rs"), "{:?}", sources[0]);
        assert!(sources[1].ends_with("lagom_mir/src/lib.rs"), "{:?}", sources[1]);
        assert!(
            sources[2].ends_with("lagom_batteries/src/lib.rs"),
            "{:?}",
            sources[2]
        );
    }

    #[test]
    fn mtime_is_present_for_existing_files_and_absent_for_missing_paths() {
        let dir = unique_dir("mtime");
        let file = dir.join("f.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(mtime(&file).is_some());
        assert!(mtime(&dir.join("missing.txt")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
