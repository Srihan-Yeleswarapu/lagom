// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom fuzz` (26.3): feed generated stdin to a program and report the first case that fails or hangs, with a deterministic seed and a one-case replay.
//!
//! Each case runs in its own `lagom run --trace` process so a hang can be killed; the parent never blocks inside an infinite loop.
//! Inputs are drawn from a fixed corpus plus random text, and every case's input depends only on `(seed, case index, max-lines)`, so `--only <n>` with the same flags reproduces a reported case exactly.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::args::{read_source, render_failure, CliError, CliResult};

const DEFAULT_SEED: u64 = 0x5EED_1234;
const DEFAULT_RUNS: u64 = 100;
const DEFAULT_TIMEOUT_MS: u64 = 1_000;
const DEFAULT_MAX_LINES: usize = 6;

/// The fixed edge-value corpus: numbers at the boundaries, empty and blank lines, text, punctuation, and a numeric-looking decimal.
const TOKENS: &[&str] = &[
    "0",
    "1",
    "-1",
    "2",
    "10",
    "42",
    "999999999999999999999999",
    "9223372036854775807",
    "-9223372036854775808",
    "0.0",
    "1.5",
    "-0",
    "hello",
    " 42 ",
    "1,2,3",
    "true",
    "false",
    "",
    "   ",
    "it's a \"quoted\" line",
];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// One deterministic input for `(seed, case)`; independent of every other case.
fn input_for(seed: u64, case: u64, max_lines: usize) -> Vec<String> {
    let mut rng = Rng::new(seed ^ case.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let count = rng.below(max_lines + 1);
    let mut lines = Vec::with_capacity(count);
    for _ in 0..count {
        let line = match rng.below(4) {
            0 => TOKENS[rng.below(TOKENS.len())].to_string(),
            1 => {
                let a = TOKENS[rng.below(TOKENS.len())];
                let b = TOKENS[rng.below(TOKENS.len())];
                format!("{a} {b}")
            }
            2 => random_text(&mut rng),
            _ => {
                let a = TOKENS[rng.below(TOKENS.len())];
                format!("{} {a}", TOKENS[rng.below(TOKENS.len())])
            }
        };
        lines.push(line);
    }
    lines
}

fn random_text(rng: &mut Rng) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789 _-+*/.,!?\"'";
    let len = 1 + rng.below(16);
    let mut s = String::with_capacity(len);
    for _ in 0..len {
        s.push(ALPHABET[rng.below(ALPHABET.len())] as char);
    }
    s
}

struct CaseResult {
    status: Option<std::process::ExitStatus>,
    timed_out: bool,
    stderr: String,
    elapsed: Duration,
}

/// Run one generated case in a child `lagom run --trace`, killing it after `timeout`.
/// Its stdout is discarded: fuzzing cares about failure, not output.
fn run_case(exe: &Path, path: &Path, lines: &[String], timeout: Duration) -> std::io::Result<CaseResult> {
    let mut child = Command::new(exe)
        .args(["run", "--trace"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        for line in lines {
            // A write to a child that exited early is not itself a fuzz finding.
            let _ = writeln!(stdin, "{line}");
        }
    }
    // Drain stderr while the child runs.
    // Reading only after exit can fill the pipe on a large failure report and turn a completed run into a false timeout.
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "child stderr missing"))?;
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let stderr = stderr_reader.join().unwrap_or_default();
            return Ok(CaseResult {
                status: Some(status),
                timed_out: false,
                stderr,
                elapsed: start.elapsed(),
            });
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let status = child.wait()?;
            let stderr = stderr_reader.join().unwrap_or_default();
            return Ok(CaseResult {
                status: Some(status),
                timed_out: true,
                stderr,
                elapsed: start.elapsed(),
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Quote a path for the replay command so spaces and quotes survive a copy into a shell.
/// Safe paths stay bare for readability.
fn shell_quote(path: &Path) -> String {
    let text = path.display().to_string();
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    {
        text
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn flag_value(rest: &[String], i: &mut usize, flag: &str) -> Result<String, CliError> {
    *i += 1;
    rest.get(*i).cloned().ok_or_else(|| {
        CliError::Message(format!("`{flag}` needs a value after it (try `lagom fuzz --help`)."))
    })
}

pub fn cmd_fuzz(rest: &[String]) -> CliResult {
    let mut path: Option<PathBuf> = None;
    let mut seed = DEFAULT_SEED;
    let mut runs = DEFAULT_RUNS;
    let mut only: Option<u64> = None;
    let mut timeout_ms = DEFAULT_TIMEOUT_MS;
    let mut max_lines = DEFAULT_MAX_LINES;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--seed" => {
                let v = flag_value(rest, &mut i, "--seed")?;
                seed = v.parse().map_err(|_| {
                    CliError::Message(format!("`--seed` needs a whole number, not `{v}`."))
                })?;
            }
            "--runs" => {
                let v = flag_value(rest, &mut i, "--runs")?;
                runs = v.parse().map_err(|_| {
                    CliError::Message(format!("`--runs` needs a whole number, not `{v}`."))
                })?;
            }
            "--only" => {
                let v = flag_value(rest, &mut i, "--only")?;
                only = Some(v.parse().map_err(|_| {
                    CliError::Message(format!("`--only` needs a case number, not `{v}`."))
                })?);
            }
            "--timeout-ms" => {
                let v = flag_value(rest, &mut i, "--timeout-ms")?;
                timeout_ms = v.parse().map_err(|_| {
                    CliError::Message(format!("`--timeout-ms` needs a whole number, not `{v}`."))
                })?;
            }
            "--max-lines" => {
                let v = flag_value(rest, &mut i, "--max-lines")?;
                max_lines = v.parse().map_err(|_| {
                    CliError::Message(format!("`--max-lines` needs a whole number, not `{v}`."))
                })?;
            }
            "--help" | "-h" => {
                println!(
                    "lagom fuzz [file] [--runs N] [--seed N] [--only N] [--timeout-ms N] [--max-lines N]\n\n\
                     Generates stdin cases and reports the first that fails or hangs.\n\
                     Every case is deterministic: `--only N` replays case N for a seed."
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown fuzz flag `{other}` (try `lagom fuzz --help`)."
                )));
            }
            other => {
                if path.is_some() {
                    return Err(CliError::Message(format!(
                        "`lagom fuzz` takes one file, but got `{other}` too."
                    )));
                }
                path = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    if runs == 0 && only.is_none() {
        return Err(CliError::Message(
            "`--runs 0` would prove nothing; run at least one case or use `--only <n>`."
                .to_string(),
        ));
    }

    let path = path.unwrap_or_else(|| PathBuf::from("main.lagom"));
    if !path.exists() {
        return Err(CliError::Message(format!(
            "no such file: {} — pass a .lagom file, or run from a project directory.",
            path.display()
        )));
    }
    let src = read_source(&path)?;
    // Reject syntax/type errors before spending a single fuzz case on them.
    let fe = lagom_driver::frontend(&src).map_err(|e| render_failure(&path, &src, &e))?;
    let _ = fe;

    let exe = std::env::current_exe()
        .map_err(|e| CliError::Tool(format!("locating the lagom binary: {e}")))?;
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let cases: Vec<u64> = match only {
        Some(case) => vec![case],
        None => (0..runs).collect(),
    };

    println!(
        "fuzzing {} — {} case{}, seed {seed}, timeout {timeout_ms}ms",
        path.display(),
        cases.len(),
        if cases.len() == 1 { "" } else { "s" }
    );

    for case in cases {
        let lines = input_for(seed, case, max_lines);
        let result = run_case(&exe, &path, &lines, timeout)
            .map_err(|e| CliError::Tool(format!("starting a fuzz case: {e}")))?;
        let failed = result.timed_out
            || result
                .status
                .as_ref()
                .map(|s| !s.success())
                .unwrap_or(true);
        if !failed {
            continue;
        }

        println!("\n---- fuzz found a failure ----");
        println!("case {case} of seed {seed}");
        if result.timed_out {
            println!("timed out after {}ms", result.elapsed.as_millis());
        } else if let Some(status) = &result.status {
            match status.code() {
                Some(code) => println!("exit status: {code} after {}ms", result.elapsed.as_millis()),
                None => println!("terminated by a signal after {}ms", result.elapsed.as_millis()),
            }
        }
        println!("input ({} line{}):", lines.len(), if lines.len() == 1 { "" } else { "s" });
        for line in &lines {
            println!("    | {line}");
        }
        let stderr = result.stderr.trim();
        if !stderr.is_empty() {
            println!("output:");
            for line in stderr.lines().take(20) {
                println!("    {line}");
            }
        }
        println!(
            "\nreplay this case:\n    lagom fuzz {} --seed {seed} --only {case} --max-lines {max_lines} --timeout-ms {timeout_ms}",
            shell_quote(&path)
        );
        return Err(CliError::Exit(1));
    }

    println!(
        "no failures in {} case{} (seed {seed})",
        (if only.is_some() { 1 } else { runs }),
        if (if only.is_some() { 1 } else { runs }) == 1 { "" } else { "s" }
    );
    Ok(())
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_program(tag: &str, src: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "lagom_fuzz_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn rng_zero_seed_gets_a_nonzero_state_and_is_deterministic() {
        let a = Rng::new(0).0;
        assert_ne!(a, 0);
        assert_eq!(a, 0x9E37_79B9_7F4A_7C15);
        let mut first = Rng::new(42);
        let mut second = Rng::new(42);
        for _ in 0..20 {
            assert_eq!(first.next(), second.next());
        }
        let mut other = Rng::new(43);
        let mut base = Rng::new(42);
        assert_ne!(base.next(), other.next());
    }

    #[test]
    fn rng_below_stays_in_range_with_a_single_value_range() {
        let mut rng = Rng::new(123);
        assert_eq!(rng.below(0), 0);
        for _ in 0..100 {
            assert_eq!(rng.below(1), 0);
        }
        for _ in 0..200 {
            let v = rng.below(7);
            assert!(v < 7, "{v} out of range");
        }
    }

    #[test]
    fn input_for_is_deterministic_and_case_seed_dependent() {
        assert_eq!(input_for(7, 3, 6), input_for(7, 3, 6));
        let a = input_for(7, 0, 6);
        let b = input_for(7, 1, 6);
        let c = input_for(8, 0, 6);
        assert!(a != b || input_for(7, 2, 6) != input_for(7, 0, 6));
        assert!(a != c || input_for(8, 1, 6) != input_for(7, 1, 6));
    }

    #[test]
    fn input_for_respects_max_lines() {
        for case in 0..20 {
            let lines = input_for(11, case, 0);
            assert_eq!(lines.len(), 0, "max_lines 0 yields an empty input");
            let lines = input_for(11, case, 3);
            assert!(lines.len() <= 3, "case {case}: {lines:?}");
        }
    }

    #[test]
    fn input_for_draws_from_the_corpus_and_random_text() {
        let mut saw_corpus = false;
        let mut saw_multi = false;
        for case in 0..80 {
            for line in input_for(99, case, 6) {
                if TOKENS.contains(&line.as_str()) {
                    saw_corpus = true;
                }
                if line.contains(' ') {
                    saw_multi = true;
                }
            }
        }
        assert!(saw_corpus, "the corpus should be sampled");
        assert!(saw_multi, "multi-word lines should be generated");
    }

    #[test]
    fn random_text_is_deterministic_and_bounded() {
        let mut rng = Rng::new(5);
        let mut other = Rng::new(5);
        for _ in 0..30 {
            let text = random_text(&mut rng);
            assert_eq!(text, random_text(&mut other));
            assert!(!text.is_empty() && text.len() <= 16, "{text:?}");
            assert!(
                text.chars().all(|c| c.is_ascii_alphanumeric() || " _-+*/.,!?\"'".contains(c)),
                "unexpected char in {text:?}"
            );
        }
    }

    #[test]
    fn shell_quote_leaves_safe_paths_bare_and_quotes_the_rest() {
        assert_eq!(shell_quote(Path::new("prog.lagom")), "prog.lagom");
        assert_eq!(shell_quote(Path::new("/tmp/a-b/c_d.lagom")), "/tmp/a-b/c_d.lagom");
        assert_eq!(shell_quote(Path::new("my prog.lagom")), "'my prog.lagom'");
        assert_eq!(shell_quote(Path::new("it's.lagom")), "'it'\\''s.lagom'");
        assert_eq!(shell_quote(Path::new("")), "''");
        assert_eq!(shell_quote(Path::new("a;rm")), "'a;rm'");
    }

    #[test]
    fn flag_value_reads_or_reports_the_missing_argument() {
        let args: Vec<String> = ["--seed", "9"].iter().map(|s| s.to_string()).collect();
        let mut i = 0;
        assert_eq!(flag_value(&args, &mut i, "--seed").unwrap(), "9");
        assert_eq!(i, 1);
        let mut i = 0;
        match flag_value(&[], &mut i, "--runs") {
            Err(CliError::Message(m)) => assert!(m.contains("`--runs` needs a value"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_fuzz_help_and_argument_errors_are_clean() {
        assert!(cmd_fuzz(&["--help".to_string()]).is_ok());
        assert!(cmd_fuzz(&["-h".to_string()]).is_ok());
        match cmd_fuzz(&["--bogus".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("unknown fuzz flag"), "{m}"),
            other => panic!("{other:?}"),
        }
        for flag in ["--seed", "--runs", "--only", "--timeout-ms", "--max-lines"] {
            match cmd_fuzz(&[flag.to_string()]) {
                Err(CliError::Message(m)) => assert!(m.contains("needs a value"), "{flag}: {m}"),
                other => panic!("{flag}: {other:?}"),
            }
            match cmd_fuzz(&[flag.to_string(), "nope".to_string()]) {
                Err(CliError::Message(m)) => assert!(m.contains("whole number") || m.contains("case number"), "{flag}: {m}"),
                other => panic!("{flag}: {other:?}"),
            }
        }
        match cmd_fuzz(&["--runs".to_string(), "0".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("--runs 0"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_fuzz(&["missing.lagom".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_fuzz_rejects_broken_programs_before_running_cases() {
        let p = temp_program("broken", "say missing name\n");
        let path = p.to_str().unwrap().to_string();
        match cmd_fuzz(&[path, "--runs".to_string(), "1".to_string()]) {
            Err(CliError::Compile(text)) => assert!(text.contains("I do not know"), "{text}"),
            other => panic!("expected a rendered compile error, got {other:?}"),
        }
        match cmd_fuzz(&["a.lagom".to_string(), "b.lagom".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("takes one file"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
