// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Help and version output for the CLI (26.1).
//! The version line is stamped at build time; the usage text here is the only copy.

use super::args::CliResult;

/// CLI identity line: package version plus build profile, stamped at build time.
pub const VERSION_LINE: &str = concat!(
    "lagom ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("LAGOM_BUILD_PROFILE"),
    ")"
);

/// Top-level usage text; docs refer here instead of repeating it.
pub fn usage() -> String {
    "usage: lagom <command> [arguments]

commands:
  run [file] [--release]    compile and run a Lagom program (default: main.lagom)
  build [file] [-o out]     compile to a native executable
                            (--target <triple>; --emit-object for an object;
                             --library for a C-callable shared library + header)
  test [file]               run this file's `test` blocks (on the interpreter)
  check [file]              parse and check; show diagnostics (--json for editors)
  lsp                       the editor language server (stdio JSON-RPC: hover, goto-def, diagnostics)
  fmt [file] [--write]      print the canonically formatted source (or rewrite)
  new <name>                start a new Lagom project directory
  uninstall [--rc] [--yes]  remove an installed copy (plan only, unless --yes; --rc also cleans PATH lines in shell rc files)
  play [--seed N]           the REPL: run lines now, teach types as you go
  doc [file] [--check]      render ## doc comments to markdown (verify examples)
  add <package>             record a dependency (path, git+<url>, owner/repo, or version)
  remove <package>          drop a dependency
  publish [--registry DIR]  publish this package to a local registry (content-addressed)
  profile [file]            run with the teaching profiler (call counts)
  replay <record>           re-run a recorded LOM trace and check it matches
  bench [file]              repeat a program and report its timing distribution
  fuzz [file]               fuzz stdin inputs and report a failing case
  bind <header.h>          emit Lagom C declarations from a C header
  debug [file] [--dap]     run with line breakpoints and stepping (--dap: editor adapter)
  audit                    check dependencies and pins against advisories
  words                     print the reserved words
  explain <code>            the teaching write-up for an error code
  license                   print the license text (Apache-2.0)
"
    .to_string()
}

/// `lagom version` / `--version` / `-V`: identity line plus copyright line.
pub fn cmd_version() -> CliResult {
    println!("{VERSION_LINE}");
    if env!("LAGOM_BUILD_COMMIT").is_empty() {
        println!("built from a local checkout (no commit stamped)");
    } else {
        println!(
            "built from commit {} (source: https://github.com/Srihan-Yeleswarapu/lagom)",
            env!("LAGOM_BUILD_COMMIT")
        );
    }
    println!(
        "Copyright (c) 2026 Srihan Yeleswarapu — licensed under the Apache License 2.0."
    );
    println!("run `lagom license` for the full terms.");
    Ok(())
}

pub fn cmd_help() -> CliResult {
    print!("{}", usage());
    print!("\nCopyright (c) 2026 Srihan Yeleswarapu — Apache License 2.0 (`lagom license`).\n");
    Ok(())
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn version_line_uses_the_crate_version_and_profile() {
        assert!(VERSION_LINE.starts_with("lagom "), "{VERSION_LINE}");
        assert!(
            VERSION_LINE.contains(env!("CARGO_PKG_VERSION")),
            "{VERSION_LINE}"
        );
        assert!(!env!("LAGOM_BUILD_PROFILE").is_empty());
        assert!(VERSION_LINE.ends_with(')'), "{VERSION_LINE}");
    }

    #[test]
    fn usage_lists_every_command_and_the_apache_license() {
        let text = usage();
        for command in [
            "run", "build", "test", "check", "lsp", "fmt", "new", "uninstall", "play",
            "doc", "add", "remove", "publish", "profile", "replay", "bench", "fuzz", "bind",
            "debug", "audit", "words", "explain", "license",
        ] {
            assert!(
                text.lines().any(|l| l.trim_start().starts_with(command)),
                "usage is missing `{command}`:\n{text}"
            );
        }
        assert!(text.contains("Apache-2.0"), "{text}");
        assert!(text.contains("--json"), "check documents its editor mode: {text}");
        assert!(text.contains("main.lagom"), "{text}");
    }

    #[test]
    fn version_and_help_commands_succeed() {
        assert!(cmd_version().is_ok());
        assert!(cmd_help().is_ok());
    }
}
