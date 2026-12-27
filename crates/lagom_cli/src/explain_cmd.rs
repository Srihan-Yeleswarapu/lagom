// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom explain`: the teaching write-up for an error or lesson code.

use super::args::{read_source, render_failure, CliError, CliResult};
use super::explain;
use lagom_driver::FrontendError;
use lagom_diagnostics::SourceFile;
use std::path::PathBuf;

pub fn cmd_explain(rest: &[String]) -> CliResult {
    let Some(code) = rest.first() else {
        println!(
            "usage: lagom explain <code> [file] — every diagnostic names its code, e.g. `lagom explain E0344`.\n\nA file argument opens the page with that code's real instances in your\nprogram: each occurrence rendered with its span, note, and the context\nsuggests the compiler computed for it (did-you-mean, field tables,\nconstraint lists). The static page alone is the general rule; the\nfile section is the code's own context.\n\nAll codes:\n{}",
            explain::code_index()
        );
        return Ok(());
    };
    // Runtime lessons (R00n) and compiler codes (E0nnn) share one command: the LOM failure report names both kinds (26.5's answer 8).
    let writeup = explain::lookup(code)
        .or_else(|| explain::runtime_lesson(code));
    match writeup {
        Some(writeup) => print!("{writeup}"),
        None => {
            return Err(CliError::Message(format!(
                "no write-up for `{code}` yet.\n\nKnown codes:\n{}",
                explain::code_index()
            )))
        }
    }
    // The context pass: with a file argument, the compiler runs on the file and renders every firing of this code below the page.
    // The general rule then meets the writer's program (doc 09's ledger: the page ships the concept, the diagnostic instance ships the context).
    if let Some(path) = rest
        .get(1)
        .filter(|p| !p.starts_with('-'))
        .map(PathBuf::from)
    {
        if !path.is_file() {
            return Err(CliError::Message(format!(
                "there is no file called `{}` — the context pass needs an existing source file.",
                path.display()
            )));
        }
        let src = read_source(&path)?;
        let file_name = path.display().to_string();
        match lagom_driver::frontend(&src) {
            Ok(_) => {
                println!(
                    "\nIn {}: `{code}` does not fire — the file checks out clean.\n",
                    file_name
                );
            }
            Err(FrontendError::Diagnostics(list)) => {
                let hits: Vec<&lagom_diagnostics::Diagnostic> =
                    list.iter().filter(|d| d.code == code).collect();
                if hits.is_empty() {
                    println!(
                        "\nIn {}: `{code}` does not fire today. Other diagnostics do — run `lagom check {}` for the list.\n",
                        file_name, file_name
                    );
                } else {
                    println!("\n---------- `{code}` in {}: {} occurrence{} ----------\n", file_name, hits.len(), if hits.len() == 1 { "" } else { "s" });
                    let file = SourceFile::new(&file_name, &src);
                    for d in hits {
                        print!(
                            "{}",
                            lagom_diagnostics::render_student(&file, d)
                        );
                    }
                }
            }
            Err(other) => return Err(render_failure(&path, &src, &other)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_program(tag: &str, src: &str) -> std::path::PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_explain_cmd_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn cmd_explain_without_code_lists_all_codes() {
        assert!(cmd_explain(&[]).is_ok());
    }

    #[test]
    fn cmd_explain_prints_compiler_and_runtime_pages() {
        assert!(cmd_explain(&["E0344".to_string()]).is_ok());
        assert!(cmd_explain(&["E0302".to_string()]).is_ok());
        assert!(cmd_explain(&["R001".to_string()]).is_ok());
        assert!(cmd_explain(&["R005".to_string()]).is_ok());
    }

    #[test]
    fn cmd_explain_rejects_unknown_codes() {
        match cmd_explain(&["ZZZ999".to_string()]) {
            Err(CliError::Message(m)) => {
                assert!(m.contains("no write-up for `ZZZ999`"), "{m}");
                assert!(m.contains("Known codes:"), "{m}");
                assert!(m.contains("E0344"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        match cmd_explain(&["e0344".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no write-up"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_explain_context_pass_renders_matching_instances() {
        let failing = temp_program("failing", "say nobody\nmake x equal to 1\n");
        assert!(cmd_explain(&[
            "E0344".to_string(),
            failing.to_str().unwrap().to_string()
        ])
        .is_ok());
        let clean = temp_program("clean", "say \"ok\"\n");
        assert!(cmd_explain(&[
            "E0344".to_string(),
            clean.to_str().unwrap().to_string()
        ])
        .is_ok());
        let other = temp_program("other", "make ====\n");
        assert!(cmd_explain(&[
            "E0344".to_string(),
            other.to_str().unwrap().to_string()
        ])
        .is_ok());
        let missing = failing.parent().unwrap().join("absent.lagom");
        match cmd_explain(&[
            "E0344".to_string(),
            missing.to_str().unwrap().to_string(),
        ]) {
            Err(CliError::Message(m)) => assert!(m.contains("no file called"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(failing.parent().unwrap());
        let _ = std::fs::remove_dir_all(clean.parent().unwrap());
        let _ = std::fs::remove_dir_all(other.parent().unwrap());
    }
}
