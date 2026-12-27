// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom bench` (00 §26.3, doc 09 §6): run a program repeatedly and report the distribution of wall-clock times.
//! This is the local teaching benchmark tool, not the cross-language suite of 00 §25.1.
//! Warmup runs are discarded, the reported center is the median (which tolerates a stray scheduling spike), and the summary says what was measured.
//!
//! Three modes:
//! - native release (default): build one executable, then time whole process runs. Startup and runtime initialization are included, because that is what a student's program costs end to end.
//! - `--interpreter`: time the evaluator in-process, excluding process startup. Useful for algorithmic comparisons while iterating.
//! - `--compile`: time the compiler itself, source through codegen to an object, repeated. Linking and running are excluded, so this measures the compiler rather than the linker or the program.
//!
//! Program output is discarded (a benchmark that prints a million lines is measuring the terminal).
//! A program that reads input with `ask` is refused in the two run modes, because a benchmark must not wait for a person.
//! `--seed` pins `random` for both run backends.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::args::{read_source, render_failure, report_outcome, CliError, CliResult};

const DEFAULT_RUNS: u64 = 10;
const DEFAULT_WARMUP: u64 = 2;
const DEFAULT_SEED: u64 = 1;

struct Stats {
    median: f64,
    min: f64,
    max: f64,
    mean: f64,
    sd: f64,
}

fn nanos(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000_000_000.0
}

/// Median-first statistics over the measured runs.
/// `sd` is the sample standard deviation (n−1); a single sample has no spread.
fn stats(samples: &[Duration]) -> Stats {
    let mut values: Vec<f64> = samples.iter().map(|sample| nanos(*sample)).collect();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let median = if values.len() % 2 == 1 {
        values[values.len() / 2]
    } else {
        (values[values.len() / 2 - 1] + values[values.len() / 2]) / 2.0
    };
    let sd = if values.len() > 1 {
        (values
            .iter()
            .map(|value| (value - mean).powi(2))
            .sum::<f64>()
            / (n - 1.0))
            .sqrt()
    } else {
        0.0
    };
    Stats {
        median,
        min: values.first().copied().unwrap_or(0.0),
        max: values.last().copied().unwrap_or(0.0),
        mean,
        sd,
    }
}

fn format_nanos(value: f64) -> String {
    if value >= 1_000_000_000.0 {
        format!("{:.3} s", value / 1_000_000_000.0)
    } else if value >= 1_000_000.0 {
        format!("{:.3} ms", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.3} µs", value / 1_000.0)
    } else {
        format!("{value:.0} ns")
    }
}

fn plural(count: u64) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

fn print_summary(
    path: &Path,
    backend: &str,
    dev: bool,
    compile: Duration,
    warmup: u64,
    runs: u64,
    seed: u64,
    samples: &[Duration],
    scope: &str,
) {
    let mode = if dev { "dev" } else { "release" };
    println!("\n---- bench of {} ({backend} {mode}) ----", path.display());
    println!(
        "{}: {}",
        if backend == "native" {
            "build (front end + link)"
        } else {
            "compile (parse+check+lower)"
        },
        format_nanos(nanos(compile))
    );
    println!(
        "warmup: {warmup} run{}, samples: {runs}, seed {seed}",
        plural(warmup)
    );
    if !samples.is_empty() {
        let stats = stats(samples);
        println!("median: {}", format_nanos(stats.median));
        println!(
            "min: {}   max: {}   mean: {}   sd: {}",
            format_nanos(stats.min),
            format_nanos(stats.max),
            format_nanos(stats.mean),
            format_nanos(stats.sd)
        );
    }
    println!("\nprogram output was discarded; these are local wall-clock");
    println!("measurements of {scope}, not cross-language performance claims (D-8).");
}

fn print_compile_summary(path: &Path, dev: bool, warmup: u64, runs: u64, samples: &[Duration]) {
    let mode = if dev { "dev" } else { "release" };
    println!(
        "\n---- bench compile of {} (native {mode}) ----",
        path.display()
    );
    println!(
        "warmup: {warmup} compile{}, samples: {runs}",
        plural(warmup)
    );
    if !samples.is_empty() {
        let stats = stats(samples);
        println!("median: {}", format_nanos(stats.median));
        println!(
            "min: {}   max: {}   mean: {}   sd: {}",
            format_nanos(stats.min),
            format_nanos(stats.max),
            format_nanos(stats.mean),
            format_nanos(stats.sd)
        );
    }
    println!("\nprogram output and linking are excluded; these are local wall-clock");
    println!("measurements of the compiler (front end + codegen), not cross-language performance claims (D-8).");
}

fn flag_value(rest: &[String], i: &mut usize, flag: &str) -> Result<String, CliError> {
    *i += 1;
    rest.get(*i).cloned().ok_or_else(|| {
        CliError::Message(format!(
            "`{flag}` needs a value after it (try `lagom bench --help`)."
        ))
    })
}

fn number(rest: &[String], i: &mut usize, flag: &str) -> Result<u64, CliError> {
    let text = flag_value(rest, i, flag)?;
    text.parse()
        .map_err(|_| CliError::Message(format!("`{flag}` needs a whole number, not `{text}`.")))
}

/// `lagom bench [file] [--runs N] [--warmup N] [--seed N] [--interpreter] [--compile] [--dev]`.
pub fn cmd_bench(rest: &[String]) -> CliResult {
    let mut path: Option<PathBuf> = None;
    let mut runs = DEFAULT_RUNS;
    let mut warmup = DEFAULT_WARMUP;
    let mut seed = DEFAULT_SEED;
    let mut interpreter = false;
    let mut compile = false;
    let mut dev = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--runs" => runs = number(rest, &mut i, "--runs")?,
            "--warmup" => warmup = number(rest, &mut i, "--warmup")?,
            "--seed" => seed = number(rest, &mut i, "--seed")?,
            "--interpreter" => interpreter = true,
            "--compile" => compile = true,
            "--dev" => dev = true,
            "--help" | "-h" => {
                println!(
                    "lagom bench [file] [--runs N] [--warmup N] [--seed N] [--interpreter] [--compile] [--dev]\n\n\
                     Run a program repeatedly and report its wall-clock distribution.\n\
                     The default builds a native release executable once and times whole\n\
                     process runs (startup included); --interpreter times the evaluator\n\
                     in-process instead; --compile times the compiler (front end + codegen)\n\
                     without linking or running the program. Warmup runs are discarded;\n\
                     median, min, max, mean, and sample standard deviation are reported.\n\
                     Output is discarded, and programs that use `ask` are refused in run\n\
                     modes because a benchmark must not wait for input. These are local\n\
                     measurements, not cross-language performance claims."
                );
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Message(format!(
                    "unknown bench flag `{other}` (try `lagom bench --help`)."
                )));
            }
            other => {
                if path.is_some() {
                    return Err(CliError::Message(format!(
                        "`lagom bench` takes one file, but got `{other}` too."
                    )));
                }
                path = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }

    if runs == 0 {
        return Err(CliError::Message(
            "`--runs` must be at least 1 — a benchmark with no samples proves nothing.".to_string(),
        ));
    }
    if compile && interpreter {
        return Err(CliError::Message(
            "`--compile` times the compiler; it cannot be combined with `--interpreter`."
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
    if !compile && lagom_driver::needs_input(&src) {
        return Err(CliError::Message(format!(
            "{} reads input with `ask`, and a benchmark cannot wait for a person. \
             Remove the input for the benchmark, or use `lagom run`.",
            path.display()
        )));
    }

    if compile {
        bench_compile(&path, &src, runs, warmup, dev)
    } else if interpreter {
        bench_interpreter(&path, &src, runs, warmup, seed, dev)
    } else {
        bench_native(&path, &src, runs, warmup, seed, dev)
    }
}

fn bench_compile(path: &Path, src: &str, runs: u64, warmup: u64, dev: bool) -> CliResult {
    let mut samples = Vec::with_capacity(runs as usize);
    for index in 0..(warmup + runs) {
        let started = Instant::now();
        let compiled = lagom_driver::compile_object(src, dev, true)
            .map_err(|error| render_failure(path, src, &error))?;
        let elapsed = started.elapsed();
        if index == 0 && !compiled.has_entry {
            return Err(CliError::Message(format!(
                "{} has no program body to benchmark (it declares tests or functions only).",
                path.display()
            )));
        }
        if index >= warmup {
            samples.push(elapsed);
        }
    }
    print_compile_summary(path, dev, warmup, runs, &samples);
    Ok(())
}

fn bench_interpreter(
    path: &Path,
    src: &str,
    runs: u64,
    warmup: u64,
    seed: u64,
    dev: bool,
) -> CliResult {
    let started = Instant::now();
    let mut frontend =
        lagom_driver::frontend(src).map_err(|error| render_failure(path, src, &error))?;
    let compile = started.elapsed();
    if !frontend.has_entry {
        return Err(CliError::Message(format!(
            "{} has no program body to benchmark (it declares tests or functions only).",
            path.display()
        )));
    }

    let mut samples = Vec::with_capacity(runs as usize);
    for index in 0..(warmup + runs) {
        let mut interp = if dev {
            lagom_interp::Interp::dev(&mut frontend.mir)
        } else {
            lagom_interp::Interp::release(&mut frontend.mir)
        };
        interp.host = lagom_interp::Host::with_seed(Vec::new(), seed);
        let started = Instant::now();
        let outcome = interp.run(&frontend.mir, src);
        let elapsed = started.elapsed();
        match outcome {
            lagom_interp::RunOutcome::Completed => {}
            other => return report_outcome(other),
        }
        if index >= warmup {
            samples.push(elapsed);
        }
    }

    print_summary(
        path,
        "interpreter",
        dev,
        compile,
        warmup,
        runs,
        seed,
        &samples,
        "evaluator runs (excluding process startup)",
    );
    Ok(())
}

fn bench_native(path: &Path, src: &str, runs: u64, warmup: u64, seed: u64, dev: bool) -> CliResult {
    let build = lagom_driver::NativeBuild::new("bench").map_err(CliError::Tool)?;
    let started = Instant::now();
    let compiled = lagom_driver::compile_object(src, dev, true)
        .map_err(|error| render_failure(path, src, &error))?;
    if !compiled.has_entry {
        let _ = std::fs::remove_dir_all(&build.dir);
        return Err(CliError::Message(format!(
            "{} has no program body to benchmark (it declares tests or functions only).",
            path.display()
        )));
    }
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("program");
    let exe_name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    };
    let exe = build.dir.join(exe_name);
    lagom_driver::link(
        &build.dir,
        &compiled.object,
        &exe,
        true,
        &compiled.link_libraries,
    )
    .map_err(|error| CliError::Message(format!("linking failed: {error}")))?;
    let build_time = started.elapsed();

    let mut samples = Vec::with_capacity(runs as usize);
    for index in 0..(warmup + runs) {
        let started = Instant::now();
        let output = Command::new(&exe)
            .env("LAGOM_SEED", seed.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|error| CliError::Message(format!("running {}: {error}", exe.display())))?;
        let elapsed = started.elapsed();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() {
                eprintln!("{}", stderr.trim_end());
            }
            let code = output.status.code().unwrap_or(1).max(1) as u8;
            let _ = std::fs::remove_dir_all(&build.dir);
            return Err(CliError::Exit(code));
        }
        if index >= warmup {
            samples.push(elapsed);
        }
    }
    let _ = std::fs::remove_dir_all(&build.dir);

    print_summary(
        path,
        "native",
        dev,
        build_time,
        warmup,
        runs,
        seed,
        &samples,
        "whole process runs (including startup)",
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
            "lagom_bench_cov_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("prog.lagom");
        std::fs::write(&p, src).unwrap();
        p
    }

    #[test]
    fn nanos_converts_durations_to_nanoseconds() {
        assert_eq!(nanos(Duration::from_nanos(5)), 5.0);
        assert_eq!(nanos(Duration::from_micros(2)), 2000.0);
        assert_eq!(nanos(Duration::from_secs(1)), 1_000_000_000.0);
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn stats_computes_median_mean_min_max_for_odd_samples() {
        let samples = [
            Duration::from_nanos(30),
            Duration::from_nanos(10),
            Duration::from_nanos(20),
        ];
        let s = stats(&samples);
        assert!(close(s.min, 10.0), "{}", s.min);
        assert!(close(s.max, 30.0), "{}", s.max);
        assert!(close(s.median, 20.0), "{}", s.median);
        assert!(close(s.mean, 20.0), "{}", s.mean);
        // Sample sd of [10,20,30]: sqrt((100+0+100)/2) = 10.
        assert!(close(s.sd, 10.0), "{}", s.sd);
    }

    #[test]
    fn stats_computes_even_median_and_single_sample_spread() {
        let s = stats(&[
            Duration::from_nanos(40),
            Duration::from_nanos(10),
            Duration::from_nanos(30),
            Duration::from_nanos(20),
        ]);
        assert!(close(s.median, 25.0), "{}", s.median);
        assert!(close(s.min, 10.0), "{}", s.min);
        assert!(close(s.max, 40.0), "{}", s.max);
        assert!(close(s.mean, 25.0), "{}", s.mean);
        assert!(close(s.sd, 12.909944487358056), "{}", s.sd);
        let one = stats(&[Duration::from_nanos(7)]);
        assert!(close(one.median, 7.0), "{}", one.median);
        assert_eq!(one.sd, 0.0);
        assert!(close(one.mean, 7.0), "{}", one.mean);
    }

    #[test]
    fn format_nanos_picks_the_readable_unit_at_each_boundary() {
        assert_eq!(format_nanos(0.0), "0 ns");
        assert_eq!(format_nanos(999.4), "999 ns");
        assert_eq!(format_nanos(1000.0), "1.000 µs");
        assert_eq!(format_nanos(999_999.0), "999.999 µs");
        assert_eq!(format_nanos(1_000_000.0), "1.000 ms");
        assert_eq!(format_nanos(1_500_000.0), "1.500 ms");
        assert_eq!(format_nanos(1_000_000_000.0), "1.000 s");
        assert_eq!(format_nanos(2_500_000_000.0), "2.500 s");
    }

    #[test]
    fn plural_returns_s_only_when_not_one() {
        assert_eq!(plural(0), "s");
        assert_eq!(plural(1), "");
        assert_eq!(plural(2), "s");
        assert_eq!(plural(100), "s");
    }

    #[test]
    fn flag_value_and_number_parse_and_report_errors() {
        let args: Vec<String> = ["--runs", "5"].iter().map(|s| s.to_string()).collect();
        let mut i = 0;
        assert_eq!(number(&args, &mut i, "--runs").unwrap(), 5);
        assert_eq!(i, 1);
        let mut i = 0;
        let missing = number(&[], &mut i, "--seed").unwrap_err();
        match missing {
            CliError::Message(m) => assert!(m.contains("`--seed` needs a value"), "{m}"),
            other => panic!("{other:?}"),
        }
        let bad: Vec<String> = ["--runs", "many"].iter().map(|s| s.to_string()).collect();
        let mut i = 0;
        match number(&bad, &mut i, "--runs") {
            Err(CliError::Message(m)) => {
                assert!(m.contains("whole number") && m.contains("many"), "{m}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cmd_bench_parses_help_and_rejects_bad_flags() {
        assert!(cmd_bench(&["--help".to_string()]).is_ok());
        assert!(cmd_bench(&["-h".to_string()]).is_ok());
        match cmd_bench(&["--bogus".to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("unknown bench flag"), "{m}"),
            other => panic!("{other:?}"),
        }
        let p = temp_program("flags", "say 1\n");
        let path = p.to_str().unwrap().to_string();
        let one = vec![path.clone()];
        match cmd_bench(&[one[0].clone(), one[0].clone()]) {
            Err(CliError::Message(m)) => assert!(m.contains("takes one file"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bench(&[path.clone(), "--runs".into(), "0".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("at least 1"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bench(&[path.clone(), "--compile".into(), "--interpreter".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("cannot be combined"), "{m}"),
            other => panic!("{other:?}"),
        }
        match cmd_bench(&[path, "--runs".into(), "x".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("whole number"), "{m}"),
            other => panic!("{other:?}"),
        }
        let missing = p.parent().unwrap().join("absent.lagom");
        match cmd_bench(&[missing.to_str().unwrap().to_string()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no such file"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_bench_refuses_ask_programs_in_run_modes_but_not_compile_mode() {
        let p = temp_program("ask", "ask \"name? \"\n");
        let path = p.to_str().unwrap().to_string();
        for flags in [vec!["--interpreter"], vec![]] {
            let mut args = vec![path.clone()];
            args.extend(flags.iter().map(|s| s.to_string()));
            match cmd_bench(&args) {
                Err(CliError::Message(m)) => {
                    assert!(m.contains("reads input with `ask`"), "{m}")
                }
                other => panic!("{other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_bench_refuses_programs_without_an_entry_in_interpreter_mode() {
        let p = temp_program("noentry", "function only\n    returns number\n    gives back 1\n");
        let path = p.to_str().unwrap().to_string();
        match cmd_bench(&[path, "--interpreter".into(), "--runs".into(), "1".into(), "--warmup".into(), "0".into()]) {
            Err(CliError::Message(m)) => assert!(m.contains("no program body"), "{m}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn cmd_bench_runs_interpreter_mode_on_a_tiny_program() {
        let p = temp_program("interp", "say 1\n");
        let path = p.to_str().unwrap().to_string();
        let result = cmd_bench(&[
            path,
            "--interpreter".into(),
            "--runs".into(), "1".into(),
            "--warmup".into(), "0".into(),
            "--seed".into(), "7".into(),
        ]);
        assert!(result.is_ok(), "{result:?}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
