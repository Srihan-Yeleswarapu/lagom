// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! The native back end: source → object → executable. Owns everything about
//! producing a binary — codegen, the runtime rlib search order (including
//! the rustc-version stamp that keeps shipped rlibs honest), the rustc link
//! step, and the scratch build directory's lifecycle.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::pipeline::{frontend, FrontendError};

/// The compiled object plus the front-end facts `lagom run` needs to speak
/// honestly about a program with nothing to execute (test-only files).
pub struct CompiledObject {
    pub object: Vec<u8>,
    /// Whether the program has a script body — the thing `run` executes.
    pub has_entry: bool,
    /// How many `test` blocks the program declares.
    pub test_count: usize,
    /// 17.2: system libraries the declared C calls link against, as linker
    /// names (`sqlite3`, `m`) in stable order. Empty without C calls.
    pub link_libraries: Vec<String>,
    /// 17.3: the C-ABI exports, in declaration order.
    pub exports: Vec<lagom_lir::LirExport>,
}

/// Compile source all the way to a native object file.
///
/// `no_pdb` controls whether debug-info emission is discarded at the object
/// level. The default for user-facing builds is `true`: do not produce a
/// `.pdb` unless the caller passes `--pdb`.
pub fn compile_object(src: &str, dev: bool, no_pdb: bool) -> Result<CompiledObject, FrontendError> {
    compile_object_target(src, dev, no_pdb, None)
}

/// Compile to an object for a specific target triple (or the host when
/// `target` is `None`). This is the cross-target codegen path; linking an
/// executable still requires a runtime built for that target.
pub fn compile_object_target(
    src: &str,
    dev: bool,
    no_pdb: bool,
    target: Option<&str>,
) -> Result<CompiledObject, FrontendError> {
    let mut fe = frontend(src)?;
    // 26.5 / D-32: observability is a build mode, not a flag. The same pass
    // the interpreter runs is applied here before lowering, so a native dev
    // build records provenance and failures; release strips every probe and
    // stays silent (the release-identity invariant doc 08 owns).
    lagom_mir::instrument(
        &mut fe.mir,
        if dev {
            lagom_mir::LomConfig::DEV
        } else {
            lagom_mir::LomConfig::RELEASE
        },
    );
    let link_libraries: Vec<String> = if fe.mir.first_foreign_call().is_some() {
        let mut libs: Vec<String> = fe
            .mir
            .foreign
            .iter()
            .map(|f| f.library.strip_prefix("lib").unwrap_or(&f.library).to_string())
            .collect();
        libs.sort();
        libs.dedup();
        libs
    } else {
        Vec::new()
    };
    // LIR bakes 1-based line numbers into traps from the source text.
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
    })
}

/// The rustc shim that becomes a Lagom binary's `main`: init the runtime,
/// run the program, exit with its code (23.5: the driver drives the
/// platform linker through rustc).
const SHIM: &str = r#"
fn main() {
    let code = lagom_rt::__lagom_start();
    std::process::exit(code);
}
"#;

// ---------------------------------------------------------------------------
// The rustc-version stamp
// ---------------------------------------------------------------------------

/// Crate metadata is rustc-version-specific: linking an rlib built by a
/// different rustc dies with E0514. A package built by CI's rustc can never
/// link under the user's rustc unless the versions match — so every shipped
/// (or refreshed) bundle carries `lib/lagom/rustc.txt`, and a bundle from a
/// different rustc is treated as unusable rather than mislinked.
const RUSTC_STAMP: &str = "rustc.txt";

/// The exact compiler a bundle must have been built by to link here.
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

/// Locate the Lagom runtime rlib, building it in an isolated target
/// directory when missing or stale. `LAGOM_RT_LIB` overrides — the escape
/// hatch for installed builds of the CLI.
///
/// Why an isolated target dir: the workspace's shared `deps/` can hold
/// several `liblagom_mir-*.rlib` variants (test units, feature sets); rustc
/// resolving the *wrong* one rejects the link (E0460). A dedicated
/// `CARGO_TARGET_DIR` holds exactly one consistent closure — `lagom_rt` and
/// everything beneath it — so resolution is deterministic. Freshness is a
/// correctness requirement: a stale rlib's dependency metadata mismatches
/// after a source edit, so the runtime is rebuilt when its sources are
/// newer than the artifact.
///
/// The search order: `LAGOM_RT_LIB` → the bundled copy next to the binary
/// (`<exe dir>/lib/lagom/` — the installed-build story, §26.1) → the
/// workspace's isolated target dir (the developer story, rebuilt on edit).
///
/// The bundled copy is trusted only when it was built by *this* rustc (see
/// the stamp above). On a mismatch, a workspace rebuild is attempted; a
/// toolchain-free install falls back to the snapshot sources shipped in
/// `lib/lagom/src/` (dependency-free, built once with plain rustc), then
/// the bundle's own rlib as a last resort (it fails honestly with E0514 if
/// genuinely incompatible).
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
    // No usable bundle: try the workspace rebuild (developer story), and if
    // that is impossible, fall back to building the package's snapshot
    // sources with plain rustc (the toolchain-free install story).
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

/// The runtime for a target triple. The host path keeps the full bundled /
/// snapshot search order; a cross target builds (or reuses) a runtime under
/// `target/lagom-rt/<triple>/`, which requires the target's Rust std.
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

/// Build the runtime for `triple` with cargo. The artifact lives beside the
/// host's isolated runtime dir, keyed by the triple so two targets never
/// share an rlib (metadata is target-specific just as it is
/// rustc-version-specific).
fn cross_runtime_rlib(triple: &str) -> Result<(PathBuf, PathBuf), String> {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let workspace = Path::new(manifest).join("../..");
    // An installed binary has no source checkout to run cargo in; its
    // bundled snapshot sources build the target runtime with plain rustc.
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

/// The bundled copies next to the binary, in preference order:
///
/// 1. `lib/lagom/built/<profile>/` — a runtime **self-built** from the
///    package's snapshot sources by *this* rustc (its own stamp).
/// 2. `lib/lagom/` — the rlib **shipped** with the package (its stamp in
///    `lib/lagom/rustc.txt`).
///
/// A candidate wins only when its stamp matches the local rustc (rlibs are
/// rustc-version-specific; see the stamp note above) and — for the shipped
/// copy — it is newer than every runtime source file, so a developer
/// running a release binary from inside the workspace never links a stale
/// bundle.
fn bundled_rlib() -> Option<(PathBuf, PathBuf)> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let lib_dir = exe_dir.join("lib/lagom");
    let local = local_rustc();
    let stamped_for_this_rustc = |stamp_path: &Path| {
        std::fs::read_to_string(stamp_path)
            .map(|s| Some(s.trim()) == local.as_deref())
            .unwrap_or(false)
    };
    // 1. The self-built snapshot copy.
    let built = lib_dir.join("built").join(env!("LAGOM_RT_PROFILE"));
    let built_rlib = built.join("liblagom_rt.rlib");
    if built_rlib.exists() && stamped_for_this_rustc(&built.join(RUSTC_STAMP)) {
        if !newer_sources_exist(&built_rlib) {
            return Some((built_rlib, built));
        }
    }
    // 2. The shipped copy.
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

/// Any runtime source file newer than `rlib` (sources of an installed
/// package don't exist, so an installed build is never "stale").
fn newer_sources_exist(rlib: &Path) -> bool {
    let rm = match mtime(rlib) {
        Some(rm) => rm,
        None => return true,
    };
    runtime_sources()
        .iter()
        .any(|s| mtime(s).map(|sm| sm > rm).unwrap_or(false))
}

/// Whether the snapshot sources shipped inside a package exist — the
/// condition under which the rustc-only rebuild fallback can run.
fn snapshot_fallback_available() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lib/lagom/src/lagom_rt")))
        .map(|p| p.is_dir())
        .unwrap_or(false)
}

/// The workspace's isolated target dir, rebuilt when its sources are newer
/// than the artifact (the developer story).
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

/// Last-resort rebuild source: the runtime snapshot shipped inside a
/// package at `lib/lagom/src/` (the six dependency-free crates). The chain
/// builds into `<bundled lib>/built/<profile>/`; the bundle stamp written
/// on success routes later runs through the normal bundled path.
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

/// The snapshot runtime for a cross target, keyed under `built/<triple>/` so
/// it never shadows the host rlib. Used when an installed `lagom` has no
/// source checkout to run cargo in.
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

/// Compile one snapshot crate into `out_dir`, naming every previously
/// built chain crate with an explicit `--extern` (2018+ edition resolution
/// requires it — `-L dependency` alone does not bind names).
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

/// Build the full snapshot chain diagnostics → ast → sema → hir → mir → rt
/// with plain rustc (no cargo), each crate compiled against the previous
/// ones' outputs. `src_root/<crate>/lib.rs` are the sources; rlibs land in
/// `out_dir`. Every crate in the runtime tree is dependency-free.
fn build_snapshot_chain(
    src_root: &Path,
    out_dir: &Path,
    target: Option<&str>,
) -> Result<(), ()> {
    const CHAIN: [&str; 6] =
        ["lagom_diagnostics", "lagom_ast", "lagom_sema", "lagom_hir", "lagom_mir", "lagom_rt"];
    let mut built: Vec<(&str, PathBuf)> = Vec::new();
    for name in CHAIN {
        let externs: Vec<(&str, &Path)> =
            built.iter().map(|(n, p)| (*n, p.as_path())).collect();
        compile_snapshot_crate(name, &src_root.join(name), out_dir, &externs, target)?;
        built.push((name, out_dir.join(format!("lib{name}.rlib"))));
    }
    Ok(())
}

/// Rebuild the runtime from the package's snapshot sources into the
/// `built/<profile>/` directory and stamp it so later runs take the normal
/// bundle path.
fn build_runtime_from_source(rt_rlib: &Path, target: Option<&str>) -> Result<(), ()> {
    // `rt_rlib` lives under lib/lagom/built/...; find the `built` ancestor
    // so both host (`built/<profile>`) and cross (`built/<triple>/<profile>`)
    // layouts resolve to lib/lagom/src/.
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

    /// The scratch dir must separate builders launched inside one clock
    /// tick — same label (every `main.lagom` keys the stem), same tick,
    /// still distinct dirs. The old clock-only salt let two racing `lagom
    /// run` processes share ONE exe path and execute each other's linked
    /// binary (observed live: a consumer printed the other consumer's
    /// output). The pid salt closes it.
    #[test]
    fn native_build_never_collides_within_one_tick() {
        // Threads = same pid, simultaneous `new(label)` = one tick likely;
        // collect every dir while the builds are alive.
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

    /// The snapshot fallback's whole premise: the six runtime-tree crates
    /// build with plain rustc — no cargo, no registry, nothing else — and
    /// the result links against the shim exactly like a cargo-built rlib.
    /// This is what lets a downloaded package work under a rustc that did
    /// not build it (the CI install-test pins the full flow).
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
        for name in [
            "lagom_diagnostics",
            "lagom_ast",
            "lagom_sema",
            "lagom_hir",
            "lagom_mir",
            "lagom_rt",
        ] {
            let dir = src_root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = env!("CARGO_MANIFEST_DIR");
            let src = Path::new(manifest)
                .join(format!("../{name}/src/lib.rs"));
            std::fs::copy(&src, dir.join("lib.rs")).unwrap();
        }
        build_snapshot_chain(&src_root, &out_dir, None).expect("snapshot chain builds");
        assert!(out_dir.join("liblagom_rt.rlib").exists());

        // The proof: link the production shim against the snapshot rlibs.
        // A real build's `lagom_main` comes from the compiled object; here a
        // stub defines it so the link resolves exactly the same symbols.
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

    /// The installed-package fallback for cross builds: the same snapshot
    /// chain builds a target-specific runtime with plain rustc.
    #[test]
    fn snapshot_chain_builds_a_cross_target_runtime() {
        let triple = "x86_64-apple-darwin";
        // `--print target-libdir` succeeds even when the target's std was
        // never installed, so look for the std rlib itself.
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
        for name in [
            "lagom_diagnostics",
            "lagom_ast",
            "lagom_sema",
            "lagom_hir",
            "lagom_mir",
            "lagom_rt",
        ] {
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
fn runtime_sources() -> [PathBuf; 2] {
    let manifest = env!("CARGO_MANIFEST_DIR");
    [
        Path::new(manifest).join("../lagom_rt/src/lib.rs"),
        Path::new(manifest).join("../lagom_mir/src/lib.rs"),
    ]
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Build the runtime rlib in the *matching* profile — a release `lagom`
/// binary must never be handed a debug rlib, and vice versa. The build is
/// quiet but not blind: on failure the compiler's own message surfaces in
/// the driver error, so a broken toolchain is diagnosable from the CLI
/// error alone. After a successful build the bundled copy next to the
/// binary (`<exe dir>/lib/lagom/`, §26.1) is refreshed best-effort, so an
/// installed `lagom` keeps working after the source checkout is deleted.
fn build_runtime(
    workspace: &Path,
    profile: &str,
    target_dir: &Path,
    toolchain: &[&str],
) -> Result<(), String> {
    // `CARGO_TARGET_DIR` names the profile subdirectory's parent and cargo
    // appends its own `debug`/`release` — point it one level up.
    let parent = target_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| target_dir.to_path_buf());
    let mut cmd = Command::new("cargo");
    cmd.args(toolchain);
    // `--message-format=json` names every file the build produced, which is
    // the only layout-independent way to find the runtime's dependency
    // rlibs (see `materialize_deps`); progress and errors stay on stderr.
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

/// Whether `<target_dir>/deps/` already holds the runtime's dependency
/// rlibs. A fresh `liblagom_rt.rlib` with no `deps/` beside it cannot link a
/// program (E0463 for `lagom_mir`), so a missing directory counts as stale.
fn deps_ready(target_dir: &Path) -> bool {
    std::fs::read_dir(target_dir.join("deps"))
        .map(|entries| {
            entries.flatten().any(|e| {
                e.path().extension().is_some_and(|ext| ext == "rlib")
            })
        })
        .unwrap_or(false)
}

/// Materialize the runtime's dependency rlibs as `<target_dir>/deps/`.
///
/// Cargo 1.100's build-dir layout keeps intermediate artifacts under
/// `build/<package>/<unit-hash>/` and no longer maintains a shared `deps/`
/// directory, so `rustc -L dependency=…` would have nothing to search (the
/// program fails with E0463: \"can't find crate for `lagom_mir`\"). Cargo's
/// JSON messages name every file a build produced — the layout-independent
/// contract — so those rlibs are copied into one flat directory, which is
/// exactly the `deps` layout installed packages ship.
fn materialize_deps(target_dir: &Path, stdout: &[u8]) -> Result<(), String> {
    let deps = target_dir.join("deps");
    std::fs::create_dir_all(&deps).map_err(|e| format!("{}: {e}", deps.display()))?;
    for line in String::from_utf8_lossy(stdout).lines() {
        if !line.contains("\"reason\":\"compiler-artifact\"") {
            continue;
        }
        for path in artifact_filenames(line) {
            let src = Path::new(&path);
            // Skip the uplifted top-level copy: `--extern lagom_rt=` points
            // at it directly, and a same-named file in `deps/` is noise.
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

/// The `.rlib` paths of one cargo `compiler-artifact` message.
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

/// Decode the JSON string that starts just past an opening quote; returns
/// the text and the index just past its closing quote.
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

/// Copy a freshly built runtime into the bundle next to this binary,
/// best-effort: the workspace build keeps working if the exe dir is not
/// writable or the layout is unexpected.
fn refresh_bundle(workspace: &Path, rt_dir: &Path) {
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    else {
        return;
    };
    // Never write a bundle inside the workspace's target tree — target dirs
    // participate in link resolution (`-L dependency=…`) and a copy landing
    // there races concurrently-linking rustc processes (they mmap the rlib
    // mid-write). This is exactly where test binaries run from.
    if exe_dir.starts_with(workspace.join("target")) {
        return;
    }
    let bundle_dir = exe_dir.join("lib/lagom");
    let Ok(_) = std::fs::create_dir_all(bundle_dir.join("deps")) else {
        return;
    };
    // Atomic per file: copy to a temp name, then rename over the target, so
    // a concurrent reader never sees a partial rlib.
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
    // Stamp the bundle with this rustc: a shipped rlib only links under the
    // rustc that built it, and the stamp makes that checkable in one read.
    if let Some(host) = local_rustc() {
        let _ = std::fs::write(bundle_dir.join(RUSTC_STAMP), host);
    }
}

/// Link a Lagom object into an executable. `build_dir` receives the shim
/// and the object; the result is the executable path.
pub fn link(
    build_dir: &Path,
    object: &[u8],
    out: &Path,
    no_pdb: bool,
    libraries: &[String],
) -> Result<PathBuf, String> {
    link_target(build_dir, object, out, no_pdb, libraries, None)
}

/// Link a Lagom object for a specific target triple (or the host when
/// `target` is `None`). The shim and runtime are built for that target too.
pub fn link_target(
    build_dir: &Path,
    object: &[u8],
    out: &Path,
    no_pdb: bool,
    libraries: &[String],
    target: Option<&str>,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(build_dir).map_err(|e| format!("build dir: {e}"))?;
    // The `-o` path's parent may not exist yet (`lagom build -o out/x`).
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
    // 17.2: the declared C libraries as linker inputs. `-l<name>` reaches the
    // platform linker through rustc, the same toolchain the object links with.
    let link_args: Vec<String> = libraries
        .iter()
        .flat_map(|lib| ["-C".to_string(), format!("link-arg=-l{lib}")])
        .collect();
    let mut link = Command::new("rustc");
    if let Some(triple) = target {
        link.args(["--target", triple]);
    }
    // Cross linkers are environment-provided: a musl target can link with
    // rust-lld and its bundled crt objects (`LAGOM_TARGET_LINKER=rust-lld`,
    // `LAGOM_TARGET_LINK_SELF_CONTAINED=1`), while a GNU target names its
    // cross `cc`. The host path is unchanged when neither is set.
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
        // rustc prints the real reason (E0514 for a version-mismatched
        // rlib, E0460 for stale metadata); surface its last lines so the
        // CLI error alone is diagnosable.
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

/// 17.3: the generated C header for a library's exports.
pub fn c_header(stem: &str, exports: &[lagom_lir::LirExport]) -> String {
    let guard: String = format!("LAGOM_{stem}_H")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect();
    let mut out = String::new();
    out.push_str("/* Generated by `lagom build --library`. Do not edit. */\n");
    out.push_str(&format!("#ifndef {guard}\n#define {guard}\n\n"));
    out.push_str("#include <stdint.h>\n\n");
    out.push_str("#ifdef __cplusplus\nextern \"C\" {\n#endif\n\n");
    for ex in exports {
        let params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ty = p.c_type(true);
                let sep = if ty.ends_with('*') { "" } else { " " };
                format!("{ty}{sep}p{i}")
            })
            .collect();
        // A strict C prototype: `f()` means "unspecified arguments", which is
        // not what an exported zero-parameter function promises.
        let params = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };
        let ret = ex.ret.c_type(false);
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

/// 17.3: the shared-library extension for a host or cross target.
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

/// The Rust shim that re-exports the object's C wrappers under their public
/// names and supplies the one owned-string release function. `export_name`
/// lets the Rust identifiers stay fixed even when a Lagom name is a Rust
/// keyword; the C symbol is exactly the header's name.
fn library_shim(exports: &[lagom_lir::LirExport]) -> String {
    let mut out = String::from("/* Generated by `lagom build --library`. */\n");
    let rust_ty = |abi: lagom_lir::ExportAbi, param: bool| match abi {
        lagom_lir::ExportAbi::Number => "i64",
        lagom_lir::ExportAbi::Decimal => "f64",
        lagom_lir::ExportAbi::Text if param => "*const std::os::raw::c_char",
        lagom_lir::ExportAbi::Text => "*mut std::os::raw::c_char",
    };
    for (i, ex) in exports.iter().enumerate() {
        let extern_params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(n, p)| format!("p{n}: {}", rust_ty(*p, true)))
            .collect();
        out.push_str(&format!(
            "extern \"C\" {{ fn lagom_c_export_{i}({}) -> {}; }}\n",
            extern_params.join(", "),
            rust_ty(ex.ret, false)
        ));
        let params: Vec<String> = ex
            .params
            .iter()
            .enumerate()
            .map(|(n, p)| format!("p{n}: {}", rust_ty(*p, true)))
            .collect();
        let args: Vec<String> = (0..ex.params.len()).map(|n| format!("p{n}")).collect();
        out.push_str(&format!(
            "#[export_name = \"{symbol}\"]\npub extern \"C\" fn __lagom_export_{i}({params}) -> {ret} {{\n    unsafe {{ lagom_c_export_{i}({args}) }}\n}}\n",
            symbol = ex.symbol,
            params = params.join(", "),
            ret = rust_ty(ex.ret, false),
            args = args.join(", ")
        ));
    }
    // This call also forces rustc to link `lagom_rt`: the program object is a
    // raw `link-arg`, so without a Rust-side reference the crate would be
    // dropped as unused and every `rt_*` symbol would stay undefined.
    out.push_str(
        "#[no_mangle]\npub unsafe extern \"C\" fn lagom_free_string(s: *mut std::os::raw::c_char) {\n    lagom_rt::rt_cstring_free(s as i64);\n}\n",
    );
    out
}

/// A built library and its generated header.
pub struct LibraryArtifact {
    pub library: PathBuf,
    pub header: PathBuf,
}

/// Build a C-callable shared library (17.3): the object's exported wrappers
/// plus the Lagom runtime, packaged with a generated header.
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
    // Stage the header beside its final path, then publish it only after the
    // link succeeds: a failed build must not leave a new header describing an
    // artifact that was never written (or an old library).
    let temp_header = out.with_extension("h.tmp");
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| FrontendError::Tool(format!("{}: {e}", parent.display())))?;
        }
    }
    std::fs::write(&temp_header, c_header(&stem, &compiled.exports))
        .map_err(|e| FrontendError::Tool(format!("writing {}: {e}", temp_header.display())))?;
    let file_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lagom_library")
        .to_string();
    // Link to a staged path too: a failed rebuild must leave the previous
    // working artifact at `out` untouched, not half-replace it.
    let temp_library = out.with_file_name(format!(".{file_name}.tmp"));
    let dir = NativeBuild::new(&stem)
        .map_err(|e| FrontendError::Tool(format!("preparing the build: {e}")))?;
    let object = compiled.object;
    let libraries = compiled.link_libraries.clone();
    let shim = library_shim(&compiled.exports);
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
    // 17.2/17.3: a declared C library must reach the shared library's link
    // line too, so an exported function can call out and be called back.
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
    // Empty on Windows (a DLL records no identity). It must be a `Vec`, not
    // `unwrap_or_default()` on the array: that yields `["", ""]`, and rustc
    // reads an empty argument as a second input filename.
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

/// The identity a shared library records for itself. Without one, macOS
/// bakes the absolute build path into the dylib, so a copied artifact cannot
/// be loaded; ELF records a soname for the same reason. Windows resolves a
/// DLL by file name next to the executable and needs neither.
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

/// Replace `final_path` with `temp` only now that the build succeeded.
/// Unix `rename` replaces atomically; Windows refuses an existing
/// destination, so the old file is removed at the last moment.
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

/// Remove a staged output and any sidecars rustc wrote beside it (codegen
/// units share the staged name as a prefix). A failed build must not leave
/// hidden litter next to the previous good artifact.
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

/// A prepared native build: the object plus a scratch directory to link in.
/// The directory is removed when the build is done (Drop), so repeated
/// builds do not accumulate scratch dirs in the system temp directory.
pub struct NativeBuild {
    pub dir: PathBuf,
}

impl NativeBuild {
    /// A unique scratch directory for one build (never collides).
    /// Three salts, each closing a real hole: the **counter** keeps rapid
    /// builds inside ONE process distinct when the clock's real tick is
    /// coarser than the loop; the **pid** separates concurrent `lagom run`
    /// processes that launched inside one tick (the package tests race
    /// several per loop) — the clock-only salt once shared ONE scrub dir
    /// and exe path between them, so they executed each other's linked
    /// binary and printed each other's output; the nanos keep long-lived
    /// processes from reusing names.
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
        // Best-effort: a failed removal only leaves a temp dir behind.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Build a native executable from Lagom source.
/// Returns the path of the produced binary.
///
/// `no_pdb` controls whether debug-info emission is discarded at the object
/// level. The default for user-facing builds is `true`: `lagom build` does
/// not create a `.pdb` unless the user passes `--pdb`.
pub fn build_native(src: &str, out: &Path, dev: bool, no_pdb: bool) -> Result<PathBuf, FrontendError> {
    build_native_target(src, out, dev, no_pdb, None)
}

/// Build a native executable for a target triple. The target's runtime and
/// standard library must be installed; the executable is not run here.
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
