// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom run` and `lagom build`: the two native-backend commands. They
//! share one helper for the source → (stem, dev) → executable plumbing.

use std::path::{Path, PathBuf};

use super::args::{
    has_flag, read_source, read_stdin_lines, render_failure, report_outcome, source_path, CliError,
    CliResult,
};
use super::packages;

/// The source a run/build compiles: a project with a `Lagom.toml` merges its
/// dependency sources ahead of the entry file (the vendored merge, 20.2);
/// a bare file compiles alone. Before merging, git and registry
/// dependencies are brought on disk at their locked pins — a fresh
/// checkout builds.
fn project_source(path: &Path, explicit: bool) -> Result<String, CliError> {
    let own = read_source(path)?;
    // An explicit file argument compiles alone; the default `main.lagom` is
    // the project entry and gets the merge.
    if explicit || !Path::new(packages::MANIFEST).exists() {
        return Ok(own);
    }
    packages::ensure_vendored(Path::new("."))?;
    match packages::merged_sources(Path::new(".")) {
        Some((merged, files)) if !files.is_empty() => {
            // Replace the entry file's text with the merged whole (the entry
            // is included last by the merge).
            Ok(merged)
        }
        _ => Ok(own),
    }
}

/// Whether the source argument was explicit (vs the `main.lagom` default).
fn explicit_source(rest: &[String]) -> bool {
    rest.iter().any(|a| !a.starts_with('-') && a != "-o" && a != "--release" && a != "--pdb" && a != "--trace" && Path::new(a).exists())
}

/// Everything both commands need before touching the backend: the source,
/// its stem, the dev/release choice, and whether debug info should be
/// emitted (`--pdb`).
struct BuildRequest {
    path: PathBuf,
    src: String,
    stem: String,
    dev: bool,
    /// `true` when the user passed `--pdb`.
    want_pdb: bool,
}

impl BuildRequest {
    fn parse(rest: &[String]) -> Result<BuildRequest, CliError> {
        let path = source_path(rest)?;
        let src = project_source(&path, explicit_source(rest))?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("program")
            .to_string();
        let dev = !has_flag(rest, "--release");
        let want_pdb = has_flag(rest, "--pdb");
        Ok(BuildRequest {
            path,
            src,
            stem,
            dev,
            want_pdb,
        })
    }
}

/// `lagom run [file] [--release]` — compile and execute.
pub fn cmd_run(rest: &[String]) -> CliResult {
    // `--trace` runs on the interpreter backend (26.5.3, the teaching mode):
    // LOM probes are live and an unhandled failure prints the failure report.
    // Compile errors still render as student diagnostics, never a panic.
    if has_flag(rest, "--target") {
        return Err(CliError::Message(
            "`lagom run` cannot execute a cross-target binary.\n\nCheck the program with `lagom check`, or emit an object for another target with `lagom build <file> --target <triple> --emit-object -o <file>.o`."
                .to_string(),
        ));
    }
    if has_flag(rest, "--trace") {
        return cmd_run_trace(rest);
    }
    let req = BuildRequest::parse(rest)?;

    let build = lagom_driver::NativeBuild::new(&req.stem).map_err(CliError::Tool)?;
    let compiled = lagom_driver::compile_object(&req.src, req.dev, !req.want_pdb)
        .map_err(|e| render_failure(&req.path, &req.src, &e))?;
    // A file with no script body has nothing for `run` to execute; say so
    // instead of launching a binary that would only initialize the runtime.
    if !compiled.has_entry {
        nothing_to_run(&req.path, compiled.test_count);
        return Ok(());
    }
    let object = compiled.object;
    let exe_name = if cfg!(windows) { format!("{}.exe", req.stem) } else { req.stem };
    let exe = build.dir.join(exe_name);
    lagom_driver::link(&build.dir, &object, &exe, !req.want_pdb, &compiled.link_libraries)
        .map_err(|e| CliError::Message(format!("linking failed: {e}")))?;

    let status = std::process::Command::new(&exe)
        .status()
        .map_err(|e| CliError::Message(format!("running {}: {e}", exe.display())))?;
    match status.code() {
        Some(c) if c != 0 => Err(CliError::Exit(c as u8)),
        _ => Ok(()),
    }
}

/// The `--trace` path: the interpreter, with stdin only when the program
/// asks for it (the driver owns that policy). The same source resolution
/// as the native path — a project's dependencies merge here too, so
/// `--trace` and native builds run the same program.
fn cmd_run_trace(rest: &[String]) -> CliResult {
    let req = BuildRequest::parse(rest)?;
    let path = req.path;
    let src = req.src;
    let fe = lagom_driver::frontend(&src).map_err(|e| render_failure(&path, &src, &e))?;
    // Same honest report as the native path (the interpreter would run
    // nothing and exit silently).
    if !fe.has_entry {
        nothing_to_run(&path, fe.test_count);
        return Ok(());
    }
    let stdin = if lagom_driver::needs_input(&src) {
        read_stdin_lines()
    } else {
        Vec::new()
    };
    // One execution supplies everything: the output, the outcome, and the
    // trace timeline (26.5). Program output first, then the steps —
    // post-mortem view.
    let (report, host, outcome) =
        lagom_driver::run_traced_fe(fe, &src, stdin, None);
    // The interpreter buffers output in the host; flush it in order.
    for line in &host.stdout {
        println!("{line}");
    }
    println!("\n---- trace ----");
    print!("{report}");
    report_outcome(outcome)
}

/// `lagom build [file] [-o out] [--release]` — compile to an executable.
pub fn cmd_build(rest: &[String]) -> CliResult {
    let req = BuildRequest::parse(rest)?;
    let target = rest
        .iter()
        .position(|a| a == "--target")
        .map(|i| {
            rest.get(i + 1).cloned().ok_or_else(|| {
                CliError::Message("`--target` needs a target triple, e.g. x86_64-unknown-linux-gnu.".to_string())
            })
        })
        .transpose()?;
    let emit_object = has_flag(rest, "--emit-object");
    if target.is_some() && !emit_object {
        return Err(CliError::Message(
            "Cross-target executables are not supported by this build yet: the native link step needs a Lagom runtime built for the target.\n\nUse `lagom build <file> --target <triple> --emit-object -o <file>.o` to emit the target's object file (23.1's codegen stage)."
                .to_string(),
        ));
    }

    // `-o out` wins; otherwise the binary (or object) lands next to the
    // invocation dir.
    let out: PathBuf = match rest.iter().position(|a| a == "-o") {
        Some(i) => rest
            .get(i + 1)
            .map(PathBuf::from)
            .ok_or_else(|| CliError::Message("`-o` needs a path".to_string()))?,
        None => PathBuf::from(if emit_object {
            format!("{}.o", req.stem)
        } else if cfg!(windows) {
            format!("{}.exe", req.stem)
        } else {
            req.stem
        }),
    };

    if emit_object {
        let compiled = lagom_driver::compile_object_target(
            &req.src,
            req.dev,
            !req.want_pdb,
            target.as_deref(),
        )
        .map_err(|e| render_failure(&req.path, &req.src, &e))?;
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| CliError::Message(format!("{}: {e}", parent.display())))?;
            }
        }
        std::fs::write(&out, &compiled.object)
            .map_err(|e| CliError::Message(format!("writing {}: {e}", out.display())))?;
        println!(
            "wrote {} ({})",
            out.display(),
            target
                .map(|t| format!("{t} object"))
                .unwrap_or_else(|| "host object".to_string())
        );
        return Ok(());
    }

    let exe = lagom_driver::build_native(&req.src, &out, req.dev, !req.want_pdb)
        .map_err(|e| render_failure(&req.path, &req.src, &e))?;
    println!("built {}", exe.display());
    Ok(())
}

/// The honest report for a program with no script body: `run` executes the
/// script; tests belong to `lagom test`. Informational, exit 0 — nothing
/// failed.
fn nothing_to_run(path: &Path, test_count: usize) {
    if test_count > 0 {
        println!(
            "nothing to run in {} — it only declares tests ({} of them); run them with `lagom test`",
            path.display(),
            test_count
        );
    } else {
        println!(
            "nothing to run in {} — it only declares functions and structures",
            path.display()
        );
    }
}
