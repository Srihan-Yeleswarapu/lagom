// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom profile` (doc 09 §6): per-function call counts from the LOM ring plus inclusive wall-clock time.
//! Exact counts, no sampling.

use std::path::Path;
use std::time::Instant;

use super::args::{
    has_flag, read_source, read_stdin_lines, render_failure, report_outcome, source_path,
    CliResult,
};

/// Student-facing function name; profile rows sort stably (ties keep first-call order).
const PROFILE_ROWS: usize = 15;

fn ranked_calls(calls: &[(String, u64)]) -> Vec<(String, u64)> {
    let mut ranked = calls.to_vec();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked
}

fn ranked_times(times: &[lagom_interp::FunctionTime]) -> Vec<lagom_interp::FunctionTime> {
    let mut ranked = times.to_vec();
    ranked.sort_by(|a, b| b.elapsed.cmp(&a.elapsed));
    ranked
}

pub fn friendly_fn(name: &str) -> String {
    if let Some(owner) = name.strip_prefix("%lambda fn:") {
        return format!("a lambda inside `{owner}`");
    }
    if let Some(rest) = name.strip_prefix("%lambda ") {
        let digits = rest.len() - rest.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 {
            if let Some(owner) = rest[..rest.len() - digits].strip_suffix('s') {
                if !owner.is_empty() {
                    return format!("a lambda in `{owner}`");
                }
            }
        }
    }
    name.to_string()
}

pub fn cmd_profile(rest: &[String]) -> CliResult {
    let path = source_path(rest)?;
    let src = read_source(&path)?;
    let stdin = if lagom_driver::needs_input(&src) && !has_flag(rest, "--no-stdin") {
        read_stdin_lines()
    } else {
        Vec::new()
    };
    let t0 = Instant::now();
    let fe = match lagom_driver::frontend(&src) {
        Ok(fe) => fe,
        Err(e) => return Err(render_failure(&path, &src, &e)),
    };
    let compile_time = t0.elapsed();
    // one profiled interpreter run gives output and per-function call counts
    let (host, outcome, interp) = lagom_driver::run_fe_profiled(fe, &src, stdin, None);
    for line in &host.stdout {
        println!("{line}");
    }
    match &outcome {
        lagom_interp::RunOutcome::Completed => {}
        lagom_interp::RunOutcome::Failed { .. } | lagom_interp::RunOutcome::Panicked { .. } => {
            return report_outcome(outcome);
        }
    }
    let calls = ranked_calls(&lagom_driver::call_counts(&interp).unwrap_or_default());
    let times = ranked_times(interp.function_times());
    let tasks = interp.task_runs();

    println!("\n---- profile of {} ----", Path::new(&path).display());
    println!("compile (parse+check+lower): {:.2?}", compile_time);
    if calls.is_empty() {
        println!("no function calls recorded (straight-line script).");
    } else {
        let total: u64 = calls.iter().map(|(_, c)| c).sum();
        println!("function calls ({total} total, most frequent first):");
        for (name, count) in calls.iter().take(PROFILE_ROWS) {
            let pct = if total > 0 { (*count as f64 / total as f64) * 100.0 } else { 0.0 };
            println!("  {:>28}  {count:>8}  ({pct:.1}%)  [{name}]", friendly_fn(name));
        }
        if calls.len() > PROFILE_ROWS {
            println!(
                "  ({} more functions; the total above includes them.)",
                calls.len() - PROFILE_ROWS
            );
        }
        if interp.function_calls_dropped() > 0 {
            println!(
                "  ({} calls were not counted — the fixed function-name budget is {}.)",
                interp.function_calls_dropped(),
                lagom_interp::FUNCTION_CALL_BUDGET
            );
        }
    }
    if !times.is_empty() {
        println!("function time (inclusive, slowest first):");
        for time in times.iter().take(PROFILE_ROWS) {
            println!(
                "  {:>28}  {:.2?}  ({} runs)  [{}]",
                friendly_fn(&time.function),
                time.elapsed,
                time.runs,
                time.function
            );
        }
        if times.len() > PROFILE_ROWS {
            println!(
                "  ({} more functions were timed.)",
                times.len() - PROFILE_ROWS
            );
        }
        if interp.function_times_dropped() > 0 {
            println!(
                "  ({} calls were not timed — the fixed function-name budget is {}.)",
                interp.function_times_dropped(),
                lagom_interp::FUNCTION_TIME_BUDGET
            );
        }
    }
    let totals = interp.allocation_totals();
    let total_allocs: u64 = totals.iter().sum();
    if total_allocs == 0 {
        println!("allocations: none recorded (this run constructed no text, list, map, pair, structure, object, closure, or channel).");
    } else {
        println!("allocations ({total_allocs} total):");
        for kind in lagom_interp::AllocKind::ALL {
            let count = totals[kind.index()];
            if count > 0 {
                println!("  {:>12}  {count}", kind.label());
            }
        }
        let mut rows = interp.allocation_functions().to_vec();
        rows.sort_by(|a, b| b.total.cmp(&a.total));
        println!("allocations by function (most first):");
        for row in rows.iter().take(PROFILE_ROWS) {
            let breakdown: Vec<String> = lagom_interp::AllocKind::ALL
                .iter()
                .filter_map(|kind| {
                    let count = row.by_kind[kind.index()];
                    if count > 0 {
                        Some(format!("{} {count}", kind.label()))
                    } else {
                        None
                    }
                })
                .collect();
            println!(
                "  {:>28}  {:>8}  ({})  [{}]",
                friendly_fn(&row.function),
                row.total,
                breakdown.join(", "),
                row.function
            );
        }
        if rows.len() > PROFILE_ROWS {
            println!(
                "  ({} more functions; the total above includes them.)",
                rows.len() - PROFILE_ROWS
            );
        }
        if interp.allocation_functions_dropped() > 0 {
            println!(
                "  ({} allocations were not attributed — the fixed function-name budget is {}.)",
                interp.allocation_functions_dropped(),
                lagom_interp::ALLOC_FUNCTION_BUDGET
            );
        }
    }
    if !tasks.is_empty() {
        println!("task runs ({}):", tasks.len());
        for (index, task) in tasks.iter().enumerate() {
            println!(
                "  task {}: {} — {:.2?}{} [{}]",
                index + 1,
                friendly_fn(&task.function),
                task.elapsed,
                if task.failed { " (failed)" } else { "" },
                task.function
            );
        }
        if interp.task_runs_dropped() > 0 {
            println!(
                "  ({} later task runs were not recorded — the fixed budget is {}.)",
                interp.task_runs_dropped(),
                lagom_interp::TASK_RUN_BUDGET
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lagom_interp::FunctionTime;
    use std::time::Duration;

    #[test]
    fn calls_are_ranked_by_count() {
        let calls = vec![
            ("cold".to_string(), 1),
            ("hot".to_string(), 7),
            ("warm".to_string(), 3),
        ];
        let ranked = ranked_calls(&calls);
        let names: Vec<&str> = ranked
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["hot", "warm", "cold"]);
    }

    #[test]
    fn times_are_ranked_slowest_first() {
        let times = vec![
            FunctionTime {
                function: "quick".into(),
                elapsed: Duration::from_millis(1),
                runs: 1,
            },
            FunctionTime {
                function: "slow".into(),
                elapsed: Duration::from_millis(9),
                runs: 2,
            },
            FunctionTime {
                function: "middle".into(),
                elapsed: Duration::from_millis(4),
                runs: 1,
            },
        ];
        let ranked = ranked_times(&times);
        let names: Vec<&str> = ranked
            .iter()
            .map(|time| time.function.as_str())
            .collect();
        assert_eq!(names, ["slow", "middle", "quick"]);
    }

    #[test]
    fn friendly_fn_names_lambdas_by_their_owner() {
        assert_eq!(friendly_fn("main"), "main");
        assert_eq!(friendly_fn("double"), "double");
        assert_eq!(friendly_fn("%lambda fn:double"), "a lambda inside `double`");
        assert_eq!(friendly_fn("%lambda fn:main"), "a lambda inside `main`");
        assert_eq!(friendly_fn("%lambda mains128"), "a lambda in `main`");
        assert_eq!(friendly_fn("%lambda mains1"), "a lambda in `main`");
        assert_eq!(friendly_fn("%lambda abcs7"), "a lambda in `abc`");
    }

    #[test]
    fn friendly_fn_leaves_unrecognized_synthetic_names_unchanged() {
        assert_eq!(friendly_fn("%lambda main"), "%lambda main");
        assert_eq!(friendly_fn("%lambda fn12"), "%lambda fn12");
        assert_eq!(friendly_fn("%lambda s12"), "%lambda s12");
        assert_eq!(friendly_fn("%lambda "), "%lambda ");
        assert_eq!(friendly_fn("%lambda fn:"), "a lambda inside ``");
        assert_eq!(friendly_fn("other%lambda mains2"), "other%lambda mains2");
    }

    #[test]
    fn equal_counts_and_times_keep_first_call_order() {
        let calls = vec![
            ("a".to_string(), 2u64),
            ("b".to_string(), 5u64),
            ("c".to_string(), 2u64),
            ("d".to_string(), 5u64),
        ];
        let ranked: Vec<String> = ranked_calls(&calls).into_iter().map(|(n, _)| n).collect();
        assert_eq!(ranked, ["b", "d", "a", "c"]);
        let times = vec![
            FunctionTime { function: "a".into(), elapsed: Duration::from_millis(2), runs: 1 },
            FunctionTime { function: "b".into(), elapsed: Duration::from_millis(5), runs: 1 },
            FunctionTime { function: "c".into(), elapsed: Duration::from_millis(2), runs: 1 },
        ];
        let ranked: Vec<String> = ranked_times(&times).into_iter().map(|t| t.function).collect();
        assert_eq!(ranked, ["b", "a", "c"]);
    }
}
