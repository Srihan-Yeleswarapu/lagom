// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom run` and `lagom build`: the native-backend commands and their shared source-to-exe plumbing.

use std::path::{Path, PathBuf};

use super::args::{
    has_flag, read_stdin_lines, render_failure, report_outcome, source_path, CliError, CliResult,
};
use super::packages;
use super::replay;

/// True when the source argument was explicit; flags that take a value are skipped.
fn explicit_source(rest: &[String]) -> bool {
    let mut skip = false;
    for a in rest {
        if skip {
            skip = false;
            continue;
        }
        if a == "-o" || a == "--target" || a == "--record" || a == "--seed" {
            skip = true;
            continue;
        }
        if !a.starts_with('-') && Path::new(a).exists() {
            return true;
        }
    }
    false
}

fn flag_value(rest: &[String], flag: &str) -> Result<Option<String>, CliError> {
    let Some(i) = rest.iter().position(|a| a == flag) else {
        return Ok(None);
    };
    match rest.get(i + 1) {
        Some(v) if !v.starts_with("--") => Ok(Some(v.clone())),
        _ => Err(CliError::Message(format!("`{flag}` needs a value."))),
    }
}

struct BuildRequest {
    path: PathBuf,
    src: String,
    stem: String,
    dev: bool,
    want_pdb: bool,
}

impl BuildRequest {
    fn parse(rest: &[String]) -> Result<BuildRequest, CliError> {
        let explicit = explicit_source(rest);
        // workspace root: name the members instead of failing on a missing main.lagom
        if !explicit {
            let ctx = packages::context(Path::new("."));
            if ctx.is_virtual_workspace() {
                return Err(packages::workspace_error(&ctx));
            }
        }
        let path = source_path(rest)?;
        let src = packages::project_source(&path, explicit)?;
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

pub fn cmd_run(rest: &[String]) -> CliResult {
    // --trace runs on the interpreter; compile errors still render as student diagnostics
    if has_flag(rest, "--target") {
        return Err(CliError::Message(
            "`lagom run` cannot execute a cross-target binary.\n\nCheck the program with `lagom check`, or build it with `lagom build <file> --target <triple> -o <file>` (add `--emit-object` for the object only)."
                .to_string(),
        ));
    }
    if has_flag(rest, "--library") {
        return Err(CliError::Message(
            "`lagom run` runs a program; `--library` builds a C-callable shared library.\n\nUse `lagom build <file> --library [-o libname.<ext>]`."
                .to_string(),
        ));
    }
    // --record implies the interpreter path
    if has_flag(rest, "--trace") || has_flag(rest, "--record") {
        return cmd_run_trace(rest);
    }
    let req = BuildRequest::parse(rest)?;

    let build = lagom_driver::NativeBuild::new(&req.stem).map_err(CliError::Tool)?;
    let compiled = lagom_driver::compile_object(&req.src, req.dev, !req.want_pdb)
        .map_err(|e| render_failure(&req.path, &req.src, &e))?;
    // no script body: nothing for run to execute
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

/// `--trace`: run on the interpreter; same source resolution as the native path.
fn cmd_run_trace(rest: &[String]) -> CliResult {
    let req = BuildRequest::parse(rest)?;
    let path = req.path;
    let src = req.src;
    let fe = lagom_driver::frontend(&src).map_err(|e| render_failure(&path, &src, &e))?;
    if !fe.has_entry {
        nothing_to_run(&path, fe.test_count);
        return Ok(());
    }
    let stdin = if lagom_driver::needs_input(&src) {
        read_stdin_lines()
    } else {
        Vec::new()
    };
    let record_path = flag_value(rest, "--record")?.map(PathBuf::from);
    let seed = match flag_value(rest, "--seed")? {
        Some(v) => v.parse::<u64>().map_err(|_| {
            CliError::Message(format!("`--seed` needs a whole number, not `{v}`."))
        })?,
        None => lagom_interp::default_seed(),
    };
    // one execution gives output, outcome, and trace timeline; print output first
    let (report, host, outcome) =
        lagom_driver::run_traced_fe(fe, &src, stdin.clone(), Some(seed));
    for line in &host.stdout {
        println!("{line}");
    }
    println!("\n---- trace ----");
    print!("{report}");
    if let Some(record_path) = record_path {
        let record = replay::Record {
            source_name: path.display().to_string(),
            source: src.clone(),
            stdin,
            seed,
            stdout: host.stdout.clone(),
            report: report.clone(),
        };
        let encoded = replay::encode(&record);
        std::fs::write(&record_path, encoded)
            .map_err(|e| CliError::Message(format!("writing {}: {e}", record_path.display())))?;
        println!("\nrecorded the run to {} (seed {seed})", record_path.display());
    }
    report_outcome(outcome)
}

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
    let library = has_flag(rest, "--library");
    if emit_object && library {
        return Err(CliError::Message(
            "`--emit-object` and `--library` are different outputs; choose one.\n\n`--emit-object` writes one unlinked object; `--library` packages the program, runtime, and header as a shared library."
                .to_string(),
        ));
    }

    let out: PathBuf = match rest.iter().position(|a| a == "-o") {
        Some(i) => rest
            .get(i + 1)
            .map(PathBuf::from)
            .ok_or_else(|| CliError::Message("`-o` needs a path".to_string()))?,
        None => PathBuf::from(if emit_object {
            format!("{}.o", req.stem)
        } else if library {
            let ext = lagom_driver::library_extension(target.as_deref());
            // Windows ships <name>.dll; ELF/Mach-O use lib<name>.
            let prefix = if ext == "dll" { "" } else { "lib" };
            format!("{prefix}{}.{ext}", req.stem)
        } else if cfg!(windows) {
            format!("{}.exe", req.stem)
        } else {
            req.stem
        }),
    };

    if library {
        let artifact = lagom_driver::build_library_target(
            &req.src,
            &out,
            req.dev,
            !req.want_pdb,
            target.as_deref(),
        )
        .map_err(|e| render_failure(&req.path, &req.src, &e))?;
        match &target {
            Some(triple) => println!("built {} ({triple} C library)", artifact.library.display()),
            None => println!("built {} (C library)", artifact.library.display()),
        }
        println!("wrote {}", artifact.header.display());
        return Ok(());
    }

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

    let exe = lagom_driver::build_native_target(
        &req.src,
        &out,
        req.dev,
        !req.want_pdb,
        target.as_deref(),
    )
    .map_err(|e| render_failure(&req.path, &req.src, &e))?;
    match &target {
        Some(triple) => println!("built {} ({triple})", exe.display()),
        None => println!("built {}", exe.display()),
    }
    Ok(())
}

/// Report for a program with no script body (exit 0).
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

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_program(tag: &str, src: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_run_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn explicit_source_sees_only_existing_positional_files() {
        let p = temp_program("explicit", "say 1\n");
        let path = p.to_str().unwrap().to_string();
        assert!(explicit_source(&[path.clone()]));
        assert!(explicit_source(&["--release".into(), path.clone()]));
        assert!(explicit_source(&["-o".into(), "out".into(), path]));
        assert!(!explicit_source(&["--release".into(), "--trace".into()]));
        assert!(!explicit_source(&["does-not-exist.lagom".into()]));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn build_request_reads_source_flags_and_defaults() {
        let p = temp_program("req", "say 1\n");
        let path = p.to_str().unwrap().to_string();
        let req = BuildRequest::parse(&[path.clone()]).unwrap();
        assert_eq!(req.path, p);
        assert_eq!(req.src, "say 1\n");
        assert_eq!(req.stem, "prog");
        assert!(req.dev);
        assert!(!req.want_pdb);
        let req = BuildRequest::parse(&[path.clone(), "--release".into(), "--pdb".into()]).unwrap();
        assert!(!req.dev);
        assert!(req.want_pdb);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_run_rejects_cross_target_and_library_modes() {
        match cmd_run(&["--target".into(), "x86_64-unknown-linux-gnu".into()]) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("cannot execute a cross-target binary"), "{m}");
                assert!(m.contains("lagom build"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        match cmd_run(&["--library".into()]) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("C-callable shared library"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_run_trace_runs_a_program_and_prints_the_timeline() {
        let ok = temp_program("trace", "make x equal to 2\nmake y equal to x times 21\nsay y\n");
        let result = cmd_run(&[ok.to_str().unwrap().to_string(), "--trace".into()]);
        assert!(result.is_ok(), "{result:?}");
        let quiet = temp_program("tracetests", "test \"t\"\n    check that 1 is equal to 1\n");
        let result = cmd_run(&[quiet.to_str().unwrap().to_string(), "--trace".into()]);
        assert!(result.is_ok(), "a test-only file reports nothing to run and succeeds: {result:?}");
        let panics = temp_program("tracepanic", "say 1 divided by 0\n");
        match cmd_run(&[panics.to_str().unwrap().to_string(), "--trace".into()]) {
            Err(CliError::Exit(101)) => {}
            other => panic!("a trap exits 101, got {other:?}"),
        }
        let broken = temp_program("tracebroken", "say nobody\n");
        match cmd_run(&[broken.to_str().unwrap().to_string(), "--trace".into()]) {
            Err(CliError::Compile(text)) => assert!(text.contains("I do not know"), "{text}"),
            other => panic!("{other:?}"),
        }
        for p in [ok, quiet, panics, broken] {
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }

    #[test]
    fn cmd_build_validates_output_flags_before_building() {
        let p = temp_program("buildflags", "say 1\n");
        let path = p.to_str().unwrap().to_string();
        match cmd_build(&[path.clone(), "--emit-object".into(), "--library".into()]) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("--emit-object") && m.contains("choose one"), "{m}")
            }
            other => panic!("{other:?}"),
        }
        match cmd_build(&[path.clone(), "-o".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("`-o` needs a path"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_build(&[path, "--target".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("needs a target triple"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_build_emits_an_object_file() {
        let p = temp_program("buildobject", "say 1 + 1\n");
        let out = p.parent().unwrap().join("out.o");
        let result = cmd_build(&[
            p.to_str().unwrap().to_string(),
            "--emit-object".into(),
            "-o".into(),
            out.to_str().unwrap().to_string(),
        ]);
        assert!(result.is_ok(), "{result:?}");
        assert!(out.is_file(), "object file exists");
        assert!(std::fs::metadata(&out).unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn nothing_to_run_handles_both_messages_without_failing() {
        nothing_to_run(Path::new("prog.lagom"), 0);
        nothing_to_run(Path::new("prog.lagom"), 3);
    }
}
