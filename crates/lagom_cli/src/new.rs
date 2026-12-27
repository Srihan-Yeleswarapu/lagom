// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom new`: start a new Lagom project directory.

use std::path::Path;

use super::args::{CliError, CliResult};
use super::template::NEW_TEMPLATE;

pub fn cmd_new(rest: &[String]) -> CliResult {
    let Some(name) = rest.first() else {
        return Err(CliError::Message("usage: lagom new <name>".to_string()));
    };
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(CliError::Message("project names are single directory names".to_string()));
    }
    let dir = Path::new(name);
    if dir.exists() {
        return Err(CliError::Message(format!("{name} already exists")));
    }
    std::fs::create_dir_all(dir).map_err(|e| CliError::Message(format!("{e}")))?;
    let main = dir.join("main.lagom");
    std::fs::write(&main, NEW_TEMPLATE).map_err(|e| CliError::Message(format!("{e}")))?;
    println!("created {name}/main.lagom — try:\n\n  cd {name}\n  lagom run");
    Ok(())
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn cmd_new_without_a_name_prints_usage() {
        match cmd_new(&[]) {
            Err(CliError::Message(m)) => assert_eq!(m, "usage: lagom new <name>"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_new_rejects_path_shaped_names() {
        for name in ["a/b", "a\\b", "..", "a..b", "../x", "/abs"] {
            match cmd_new(&[name.to_string()]) {
                Err(CliError::Message(m)) => {
                    assert_eq!(m, "project names are single directory names", "{name}: {m}")
                }
                other => panic!("{name}: {other:?}"),
            }
        }
    }
}
