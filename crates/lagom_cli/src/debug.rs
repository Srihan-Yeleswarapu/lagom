// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom debug` (26.3, the M3 teaching debugger): run the program on the interpreter with line breakpoints and instruction stepping.
//!
//! This is a terminal debugger: `--break <line>` stops before the first instruction on that line; at the prompt you can continue, step one instruction, inspect locals, print a binding, add or delete breakpoints, or quit.
//! `--dap` switches the same evaluator to the editor adapter (doc 09 §5, `dap.rs`).
//! The paused values are the values a normal run would see, and each stop starts with the teaching pane's `what changed` summary (`teaching.rs`, shared with the adapter).

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use lagom_diagnostics::Span;

use super::args::{read_source, render_failure, report_outcome, CliError, CliResult};
use super::profile::friendly_fn;
use super::teaching::ChangeTracker;

pub(crate) fn line_at(src: &str, offset: usize) -> usize {
    let end = offset.min(src.len());
    src.as_bytes()[..end].iter().filter(|b| **b == b'\n').count() + 1
}

/// A stopped frame's display label.
/// User functions get source-style backticks; a friendly synthetic label (already naming its owner in backticks) is left alone so the prompt does not nest punctuation.
pub(crate) fn frame_label(function: &str) -> String {
    if function.contains('`') {
        function.to_string()
    } else {
        format!("`{function}`")
    }
}

struct TermDebug {
    src: String,
    breaks: HashSet<usize>,
    /// Pause at the next instruction after a `step`.
    stepping: bool,
    /// The first instruction always stops, so the prompt is reachable even without a breakpoint.
    started: bool,
    last_line: Option<usize>,
    /// Breakpoint lines not yet hit on the current line visit (a loop body re-arms when control leaves the line, so it can stop again next time).
    armed: HashSet<usize>,
    /// The teaching pane's memory of the last stop in each function.
    tracker: ChangeTracker,
}

impl TermDebug {
    fn new(src: String, breaks: HashSet<usize>) -> Self {
        // With breakpoints, run to the first one; without, stop at the first instruction so the prompt is always reachable.
        let started = !breaks.is_empty();
        TermDebug {
            src,
            breaks,
            stepping: false,
            started,
            last_line: None,
            armed: HashSet::new(),
            tracker: ChangeTracker::default(),
        }
    }

    fn prompt(&mut self, function: &str, span: Span, locals: &[(String, String)]) -> bool {
        let line = line_at(&self.src, span.start);
        let source_line = self.src.lines().nth(line.saturating_sub(1)).unwrap_or("");
        println!("\npaused at line {line} in {}", frame_label(function));
        println!("  {line:>3} | {source_line}");
        let changes = self.tracker.observe(function, locals);
        if !changes.is_empty() {
            println!("what changed:");
            for line in ChangeTracker::render(&changes) {
                println!("  {line}");
            }
        }
        loop {
            print!("(lagom) ");
            let _ = std::io::stdout().flush();
            let mut input = String::new();
            let read = std::io::stdin().lock().read_line(&mut input);
            match read {
                Ok(0) | Err(_) => {
                    println!("\nstopped.");
                    return false;
                }
                Ok(_) => {}
            }
            let cmd = input.trim();
            if cmd.is_empty() {
                continue;
            }
            let (head, rest) = cmd
                .split_once(char::is_whitespace)
                .map(|(h, r)| (h, r.trim()))
                .unwrap_or((cmd, ""));
            match head {
                "c" | "continue" => {
                    self.stepping = false;
                    return true;
                }
                "s" | "step" => {
                    self.stepping = true;
                    return true;
                }
                "locals" | "l" => {
                    if locals.is_empty() {
                        println!("  no named bindings yet in this frame");
                    } else {
                        for (name, value) in locals {
                            println!("  {name} = {value}");
                        }
                    }
                }
                "p" | "print" => {
                    if rest.is_empty() {
                        println!("  write `print <name>`");
                    } else if let Some((name, value)) =
                        locals.iter().find(|(n, _)| n == rest)
                    {
                        println!("  {name} = {value}");
                    } else {
                        println!("  no binding named `{rest}` in this frame");
                    }
                }
                "break" => {
                    if rest.is_empty() {
                        if self.breaks.is_empty() {
                            println!("  no breakpoints");
                        } else {
                            let mut lines: Vec<usize> = self.breaks.iter().copied().collect();
                            lines.sort_unstable();
                            let rendered: Vec<String> =
                                lines.iter().map(|l| l.to_string()).collect();
                            println!("  breakpoints: {}", rendered.join(", "));
                        }
                    } else if let Ok(n) = rest.parse::<usize>() {
                        self.breaks.insert(n);
                        println!("  breakpoint at line {n}");
                    } else {
                        println!("  write `break <line number>`");
                    }
                }
                "delete" | "d" => {
                    if let Ok(n) = rest.parse::<usize>() {
                        if self.breaks.remove(&n) {
                            println!("  removed breakpoint at line {n}");
                        } else {
                            println!("  no breakpoint at line {n}");
                        }
                    } else {
                        println!("  write `delete <line number>`");
                    }
                }
                "q" | "quit" | "exit" => {
                    println!("stopped.");
                    return false;
                }
                "h" | "help" | "?" => {
                    println!(
                        "  continue (c)   run to the next breakpoint\n  \
                         step (s)       execute one instruction\n  \
                         locals (l)     show the frame's named bindings\n  \
                         print NAME (p) show one binding\n  \
                         break N        add a breakpoint at line N\n  \
                         delete N (d)   remove a breakpoint\n  \
                         quit (q)       stop the program"
                    );
                }
                other => println!("  unknown command `{other}` — try `help`"),
            }
        }
    }
}

impl lagom_interp::DebugHook for TermDebug {
    fn wants(&mut self, _function: &str, span: Span) -> bool {
        let line = line_at(&self.src, span.start);
        if self.last_line != Some(line) {
            self.last_line = Some(line);
            self.armed = self.breaks.clone();
        }
        if !self.started {
            self.started = true;
            return true;
        }
        if self.stepping {
            return true;
        }
        self.armed.remove(&line)
    }

    fn pause(&mut self, function: &str, span: Span, locals: &[(String, String)]) -> bool {
        self.prompt(&friendly_fn(function), span, locals)
    }

    fn pause_task(
        &mut self,
        _function: &str,
        task_owner: &str,
        span: Span,
        locals: &[(String, String)],
    ) -> bool {
        let owner = frame_label(&friendly_fn(task_owner));
        self.prompt(&format!("a task started in {owner}"), span, locals)
    }
}

fn parse_breaks(value: &str) -> Result<HashSet<usize>, CliError> {
    let mut out = HashSet::new();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let n: usize = part
            .parse()
            .map_err(|_| CliError::Message(format!("`--break` needs line numbers, not `{part}`.")))?;
        if n == 0 {
            return Err(CliError::Message(
                "`--break` line numbers start at 1.".to_string(),
            ));
        }
        out.insert(n);
    }
    Ok(out)
}

pub fn cmd_debug(rest: &[String]) -> CliResult {
    let mut path: Option<PathBuf> = None;
    let mut breaks = HashSet::new();
    let mut dap = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--break" | "-b" => {
                i += 1;
                let value = rest.get(i).cloned().ok_or_else(|| {
                    CliError::Message("`--break` needs a line number after it.".to_string())
                })?;
                breaks.extend(parse_breaks(&value)?);
            }
            "--dap" => dap = true,
            "--help" | "-h" => {
                println!(
                    "lagom debug [file] [--break LINE[,LINE…]] [--dap]\n\n\
                     Run the program on the interpreter with line breakpoints.\n\
                     At the prompt: continue, step, locals, print NAME, break N,\n\
                     delete N, quit. The first instruction always stops, so a\n\
                     breakpoint is optional. `--dap` speaks the Debug Adapter\n\
                     Protocol on stdio for editors instead of the prompt."
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown debug flag `{other}` (try `lagom debug --help`)."
                )));
            }
            other => {
                if path.is_some() {
                    return Err(CliError::Message(format!(
                        "`lagom debug` takes one file, but got `{other}` too."
                    )));
                }
                path = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    let path = path.unwrap_or_else(|| PathBuf::from("main.lagom"));
    if dap {
        // The launch request may name the program, so a missing default path is a `launch` error (a DAP response), not a CLI-level failure.
        return super::dap::run(path, breaks);
    }
    if !path.exists() {
        return Err(CliError::Message(format!(
            "no such file: {} — pass a .lagom file, or run from a project directory.",
            path.display()
        )));
    }
    let src = read_source(&path)?;
    let mut fe = lagom_driver::frontend(&src).map_err(|e| render_failure(&path, &src, &e))?;
    if !fe.has_entry {
        return Err(CliError::Message(format!(
            "{} has no program body to debug (it declares tests or functions only).",
            path.display()
        )));
    }
    let mut interp = lagom_interp::Interp::dev(&mut fe.mir);
    interp.set_debug(Box::new(TermDebug::new(src.clone(), breaks)));
    interp.host.stdin = Vec::new();
    let outcome = interp.run(&fe.mir, &src);
    let host = std::mem::replace(&mut interp.host, lagom_interp::Host::new(Vec::new()));
    for line in &host.stdout {
        println!("{line}");
    }
    report_outcome(outcome)
}

#[cfg(test)]
mod break_parsing_tests {
    use super::*;

    fn parse(parts: &[&str]) -> Result<HashSet<usize>, CliError> {
        parse_breaks(&parts.join(","))
    }

    #[test]
    fn parses_comma_separated_lines_with_spaces_and_duplicates() {
        let set = parse_breaks("1, 3,3, 7").expect("valid breaks");
        assert_eq!(set, HashSet::from([1, 3, 7]));
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn empty_parts_are_ignored() {
        assert!(parse_breaks("").unwrap().is_empty());
        assert!(parse_breaks(" , , ").unwrap().is_empty());
        assert_eq!(parse_breaks("5,").unwrap(), HashSet::from([5]));
    }

    #[test]
    fn zero_and_negative_lines_are_refused() {
        match parse_breaks("0").unwrap_err() {
            CliError::Message(m) => assert!(m.contains("start at 1"), "{m}"),
            other => panic!("{other:?}"),
        }
        match parse_breaks("-1").unwrap_err() {
            CliError::Message(m) => assert!(m.contains("needs line numbers") && m.contains("-1"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn non_numeric_parts_name_the_offending_part() {
        match parse_breaks("2,abc").unwrap_err() {
            CliError::Message(m) => assert!(m.contains("abc") && m.contains("line numbers"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(parse(&["1", "2"]).is_ok());
    }
}
