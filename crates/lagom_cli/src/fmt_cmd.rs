// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom fmt`: canonical formatting.
//! Prints the result, or rewrites the file with `--write`.

use super::args::{has_flag, read_source, source_path, CliError, CliResult};
use super::fmt;

pub fn cmd_fmt(rest: &[String]) -> CliResult {
    let path = source_path(rest)?;
    let src = read_source(&path)?;
    let (program, diags) = lagom_parser::parse(&src);
    if !diags.is_empty() {
        return Err(CliError::Compile(lagom_driver::render_diagnostics(
            &path.display().to_string(),
            &src,
            &diags,
        )));
    }
    let formatted = fmt::format(&program);
    if has_flag(rest, "--write") {
        std::fs::write(&path, &formatted)
            .map_err(|e| CliError::Message(format!("writing {}: {e}", path.display())))?;
        println!("formatted {}", path.display());
    } else {
        print!("{formatted}");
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
            "lagom_fmt_cmd_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn cmd_fmt_prints_without_changing_the_file() {
        let p = temp_program("print", "make x equal to 1 plus 2\n");
        assert!(cmd_fmt(&[p.to_str().unwrap().to_string()]).is_ok());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "make x equal to 1 plus 2\n",
            "without --write the input is untouched"
        );
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_fmt_write_rewrites_canonically_and_is_idempotent() {
        let p = temp_program(
            "write",
            "function f\n  takes number called n\n  gives back n times 2\n",
        );
        let path = p.to_str().unwrap().to_string();
        assert!(cmd_fmt(&[path.clone(), "--write".into()]).is_ok());
        let once = std::fs::read_to_string(&p).unwrap();
        assert!(once.contains("    takes number called n\n"), "{once}");
        assert!(once.contains("    gives back n * 2\n"), "{once}");
        assert!(cmd_fmt(&[path, "--write".into()]).is_ok());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), once, "idempotent");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_fmt_reports_parse_errors_and_missing_files() {
        let bad = temp_program("bad", "make ==== 1\n");
        match cmd_fmt(&[bad.to_str().unwrap().to_string()]) {
            Err(CliError::Compile(text)) => assert!(text.contains("ERROR on line 1"), "{text}"),
            other => panic!("{other:?}"),
        }
        let missing = bad.parent().unwrap().join("absent.lagom");
        match cmd_fmt(&[missing.to_str().unwrap().to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(bad.parent().unwrap());
    }
}
