// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom replay` and `lagom run --trace --record`: LOM replay tooling (doc 09, D-32).
//! `replay` re-runs the recorded source with its stdin and seed and reports the first divergence.

use std::path::{Path, PathBuf};

use lagom_mir::{TraceReport, TraceStep};
use serde_json::{json, Map, Value};

use super::args::{render_failure, CliError, CliResult};

pub const FORMAT: &str = "lagom-lom-trace";
pub const VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub source_name: String,
    pub source: String,
    pub stdin: Vec<String>,
    pub seed: u64,
    pub stdout: Vec<String>,
    pub report: TraceReport,
}

pub fn encode(record: &Record) -> String {
    let steps: Vec<Value> = record.report.steps.iter().map(step_to_json).collect();
    let doc = json!({
        "format": FORMAT,
        "version": VERSION,
        "source_name": record.source_name,
        "source": record.source,
        "stdin": record.stdin,
        "seed": record.seed,
        "stdout": record.stdout,
        "dropped": record.report.dropped,
        "ended": record.report.ended,
        "steps": steps,
    });
    serde_json::to_string_pretty(&doc).expect("a record is plain JSON")
}

fn step_to_json(step: &TraceStep) -> Value {
    match step {
        TraceStep::Call { function, args } => json!({
            "step": "call",
            "function": function,
            "args": args.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        }),
        TraceStep::Bind { name, value, line } => json!({
            "step": "bind",
            "name": name,
            "value": value,
            "line": line,
        }),
        TraceStep::FunctionExit { function, value } => json!({
            "step": "exit",
            "function": function,
            "value": value,
        }),
        TraceStep::Failure {
            message,
            function,
            stack,
        } => json!({
            "step": "failure",
            "message": message,
            "function": function,
            "stack": stack,
        }),
        TraceStep::TaskSpawn {
            function,
            owner,
            keep_going,
        } => json!({
            "step": "task_spawn",
            "function": function,
            "owner": owner,
            "keep_going": keep_going,
        }),
        TraceStep::TaskStart { function } => json!({
            "step": "task_start",
            "function": function,
        }),
        TraceStep::TaskEnd { function, failed } => json!({
            "step": "task_end",
            "function": function,
            "failed": failed,
        }),
        TraceStep::TaskJoin { count } => json!({
            "step": "task_join",
            "count": count,
        }),
    }
}

pub fn decode(text: &str) -> Result<Record, String> {
    let doc: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| "a trace record must be a JSON object".to_string())?;
    let format = string_field(obj, "format")?;
    if format != FORMAT {
        return Err(format!(
            "unknown record format `{format}` (expected `{FORMAT}`)"
        ));
    }
    let version = number_field(obj, "version")?;
    if version != VERSION {
        return Err(format!(
            "unsupported record version {version} (this build reads version {VERSION})"
        ));
    }
    let source_name = string_field(obj, "source_name")?;
    let source = string_field(obj, "source")?;
    let stdin = string_array(obj, "stdin")?;
    let seed = number_field(obj, "seed")?;
    let stdout = string_array(obj, "stdout")?;
    let dropped = number_field(obj, "dropped")? as usize;
    let ended = string_field(obj, "ended")?;
    let steps_json = obj
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| "the record has no `steps` list".to_string())?;
    let mut steps = Vec::with_capacity(steps_json.len());
    for (i, step) in steps_json.iter().enumerate() {
        steps.push(parse_step(step).map_err(|e| format!("step {} is malformed: {e}", i + 1))?);
    }
    Ok(Record {
        source_name,
        source,
        stdin,
        seed,
        stdout,
        report: TraceReport {
            steps,
            dropped,
            ended,
        },
    })
}

fn parse_step(value: &Value) -> Result<TraceStep, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "each step must be a JSON object".to_string())?;
    let kind = string_field(obj, "step")?;
    Ok(match kind.as_str() {
        "call" => {
            let raw_args = obj
                .get("args")
                .and_then(Value::as_array)
                .ok_or_else(|| "`args` must be a list".to_string())?;
            let mut args = Vec::with_capacity(raw_args.len());
            for pair in raw_args {
                let parts = pair
                    .as_array()
                    .ok_or_else(|| "each argument must be a [name, value] pair".to_string())?;
                if parts.len() != 2 {
                    return Err("each argument must be a [name, value] pair".to_string());
                }
                let name = parts[0]
                    .as_str()
                    .ok_or_else(|| "an argument name must be text".to_string())?;
                let value = parts[1]
                    .as_str()
                    .ok_or_else(|| "an argument value must be text".to_string())?;
                args.push((name.to_string(), value.to_string()));
            }
            TraceStep::Call {
                function: string_field(obj, "function")?,
                args,
            }
        }
        "bind" => TraceStep::Bind {
            name: string_field(obj, "name")?,
            value: string_field(obj, "value")?,
            line: number_field(obj, "line")? as usize,
        },
        "exit" => TraceStep::FunctionExit {
            function: string_field(obj, "function")?,
            value: string_field(obj, "value")?,
        },
        "failure" => TraceStep::Failure {
            message: string_field(obj, "message")?,
            function: string_field(obj, "function")?,
            stack: string_array(obj, "stack")?,
        },
        "task_spawn" => TraceStep::TaskSpawn {
            function: string_field(obj, "function")?,
            owner: string_field(obj, "owner")?,
            keep_going: bool_field(obj, "keep_going")?,
        },
        "task_start" => TraceStep::TaskStart {
            function: string_field(obj, "function")?,
        },
        "task_end" => TraceStep::TaskEnd {
            function: string_field(obj, "function")?,
            failed: bool_field(obj, "failed")?,
        },
        "task_join" => TraceStep::TaskJoin {
            count: number_field(obj, "count")? as usize,
        },
        other => return Err(format!("unknown step kind `{other}`")),
    })
}

fn string_field(obj: &Map<String, Value>, name: &str) -> Result<String, String> {
    obj.get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("`{name}` must be text"))
}

fn bool_field(obj: &Map<String, Value>, name: &str) -> Result<bool, String> {
    obj.get(name)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("`{name}` must be true or false"))
}

fn number_field(obj: &Map<String, Value>, name: &str) -> Result<u64, String> {
    obj.get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("`{name}` must be a non-negative whole number"))
}

fn string_array(obj: &Map<String, Value>, name: &str) -> Result<Vec<String>, String> {
    let items = obj
        .get(name)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("`{name}` must be a list of text lines"))?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("`{name}` must contain only text lines"))
        })
        .collect()
}

/// Compare a replay against its record and describe the first divergence.
pub fn divergence(record: &Record, replayed: &TraceReport, replayed_stdout: &[String]) -> Option<String> {
    if record.report.dropped != replayed.dropped {
        return Some(format!(
            "the replay diverged before step 1:\n  recorded: {} oldest steps dropped\n  replayed: {} oldest steps dropped",
            record.report.dropped, replayed.dropped
        ));
    }
    let most = record.report.steps.len().max(replayed.steps.len());
    for i in 0..most {
        match (record.report.steps.get(i), replayed.steps.get(i)) {
            (Some(want), Some(got)) if want != got => {
                return Some(format!(
                    "the replay diverged at step {}:\n  recorded: {}\n  replayed: {}",
                    i + 1,
                    want.render_line(i),
                    got.render_line(i)
                ));
            }
            (Some(want), None) => {
                return Some(format!(
                    "the replay ended after {} steps; the recorded trace continues at step {}:\n  recorded: {}",
                    replayed.steps.len(),
                    i + 1,
                    want.render_line(i)
                ));
            }
            (None, Some(got)) => {
                return Some(format!(
                    "the recorded trace has {} steps; the replay continues at step {}:\n  replayed: {}",
                    record.report.steps.len(),
                    i + 1,
                    got.render_line(i)
                ));
            }
            _ => {}
        }
    }
    if record.report.ended != replayed.ended {
        return Some(format!(
            "the replay diverged at the end of the run:\n  recorded: {}\n  replayed: {}",
            record.report.ended, replayed.ended
        ));
    }
    let most_output = record.stdout.len().max(replayed_stdout.len());
    for i in 0..most_output {
        match (record.stdout.get(i), replayed_stdout.get(i)) {
            (Some(want), Some(got)) if want != got => {
                return Some(format!(
                    "the replay diverged at output line {}:\n  recorded: {want}\n  replayed: {got}",
                    i + 1
                ));
            }
            (Some(want), None) => {
                return Some(format!(
                    "the replay printed {} lines; the recorded run continues at output line {}:\n  recorded: {want}",
                    replayed_stdout.len(),
                    i + 1
                ));
            }
            (None, Some(got)) => {
                return Some(format!(
                    "the recorded run printed {} lines; the replay continues at output line {}:\n  replayed: {got}",
                    record.stdout.len(),
                    i + 1
                ));
            }
            _ => {}
        }
    }
    None
}

pub fn cmd_replay(rest: &[String]) -> CliResult {
    let Some(arg) = rest.iter().find(|a| !a.starts_with('-')) else {
        return Err(CliError::Message("usage: lagom replay <record>".to_string()));
    };
    let path = PathBuf::from(arg);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| CliError::Message(format!("reading {}: {e}", path.display())))?;
    let record = decode(&text)
        .map_err(|e| CliError::Message(format!("{}: {e}", path.display())))?;
    let fe = lagom_driver::frontend(&record.source)
        .map_err(|e| render_failure(Path::new(&record.source_name), &record.source, &e))?;
    let (report, host, _outcome) = lagom_driver::run_traced_fe(
        fe,
        &record.source,
        record.stdin.clone(),
        Some(record.seed),
    );
    println!("---- replay of {} ----", path.display());
    for line in &host.stdout {
        println!("{line}");
    }
    println!("\n---- trace ----");
    print!("{report}");
    if let Some(diverged) = divergence(&record, &report, &host.stdout) {
        return Err(CliError::Message(diverged));
    }
    println!(
        "\nreplay matches the recorded run: {} steps, seed {}.",
        record.report.steps.len(),
        record.seed
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> Record {
        Record {
            source_name: "prog.lagom".into(),
            source: "make x equal to 1\n".into(),
            stdin: vec!["ada".into()],
            seed: 42,
            stdout: vec!["1".into()],
            report: TraceReport {
                steps: vec![
                    TraceStep::Call {
                        function: "f".into(),
                        args: vec![("n".into(), "3".into())],
                    },
                    TraceStep::Bind {
                        name: "x".into(),
                        value: "1".into(),
                        line: 1,
                    },
                    TraceStep::FunctionExit {
                        function: "f".into(),
                        value: "4".into(),
                    },
                    TraceStep::Failure {
                        message: "boom".into(),
                        function: "f".into(),
                        stack: vec!["f".into()],
                    },
                    TraceStep::TaskSpawn {
                        function: "%lambda mains1".into(),
                        owner: "main".into(),
                        keep_going: true,
                    },
                    TraceStep::TaskStart {
                        function: "%lambda mains2".into(),
                    },
                    TraceStep::TaskEnd {
                        function: "%lambda mains2".into(),
                        failed: false,
                    },
                    TraceStep::TaskJoin { count: 2 },
                ],
                dropped: 0,
                ended: "the run completed.".into(),
            },
        }
    }

    #[test]
    fn encode_decode_roundtrips_every_step_kind() {
        let record = sample_record();
        let encoded = encode(&record);
        assert!(encoded.contains("\"format\": \"lagom-lom-trace\""), "{encoded}");
        let decoded = decode(&encoded).expect("decode");
        assert_eq!(decoded, record);
    }

    #[test]
    fn decode_rejects_unknown_format_version_and_malformed_steps() {
        let mut doc: Value = serde_json::from_str(&encode(&sample_record())).unwrap();
        doc["format"] = json!("something-else");
        assert!(decode(&doc.to_string()).unwrap_err().contains("unknown record format"));
        doc["format"] = json!(FORMAT);
        doc["version"] = json!(99);
        assert!(decode(&doc.to_string()).unwrap_err().contains("unsupported record version 99"));
        doc["version"] = json!(VERSION);
        doc["steps"] = json!([{"step": "bind", "name": "x", "value": "1"}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("step 1 is malformed"));
        doc["steps"] = json!([{"step": "warp"}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("unknown step kind `warp`"));
        assert!(decode("not json").unwrap_err().contains("not valid JSON"));
        assert!(decode("[]").unwrap_err().contains("JSON object"));
        doc["steps"] = json!([{"step": "call", "function": "f", "args": [["only-one"]]}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("step 1 is malformed"));
    }

    #[test]
    fn decode_rejects_missing_and_wrong_typed_fields() {
        let mut doc: Value = serde_json::from_str(&encode(&sample_record())).unwrap();
        doc.as_object_mut().unwrap().remove("seed");
        assert!(decode(&doc.to_string()).unwrap_err().contains("`seed` must be a non-negative whole number"));
        doc["seed"] = json!("42");
        assert!(decode(&doc.to_string()).unwrap_err().contains("`seed`"));
        doc["seed"] = json!(42);
        doc["stdin"] = json!([1, 2]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("`stdin` must contain only text lines"));
        doc["stdin"] = json!("ada");
        assert!(decode(&doc.to_string()).unwrap_err().contains("`stdin` must be a list"));
        doc["stdin"] = json!([]);
        doc["steps"] = json!([{"step": "task_spawn", "function": "f", "owner": "main", "keep_going": "yes"}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("`keep_going` must be true or false"));
        doc["steps"] = json!([{"step": "bind", "name": "x", "value": "1", "line": 1}, "oops"]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("step 2 is malformed"));
        doc["steps"] = json!([{"step": "failure", "message": "m", "function": "f", "stack": [7]}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("`stack` must contain only text lines"));
        doc["steps"] = json!([{"step": "bind", "name": "x", "value": "1"}]);
        assert!(decode(&doc.to_string()).unwrap_err().contains("`line` must be a non-negative whole number"));
    }

    #[test]
    fn divergence_is_none_for_an_identical_run_and_names_the_first_difference() {
        let record = sample_record();
        assert_eq!(divergence(&record, &record.report, &record.stdout), None);

        let mut report = record.report.clone();
        report.steps[1] = TraceStep::Bind {
            name: "x".into(),
            value: "2".into(),
            line: 1,
        };
        let msg = divergence(&record, &report, &record.stdout).unwrap();
        assert!(msg.contains("diverged at step 2"), "{msg}");
        assert!(msg.contains("recorded:    2. bound `x` = 1 (line 1)"), "{msg}");
        assert!(msg.contains("replayed:    2. bound `x` = 2 (line 1)"), "{msg}");

        let mut short = record.report.clone();
        short.steps.truncate(3);
        let msg = divergence(&record, &short, &record.stdout).unwrap();
        assert!(msg.contains("replay ended after 3 steps"), "{msg}");
        assert!(msg.contains("step 4"), "{msg}");

        let mut long = record.report.clone();
        long.steps.push(TraceStep::TaskJoin { count: 9 });
        let msg = divergence(&record, &long, &record.stdout).unwrap();
        assert!(msg.contains("recorded trace has 8 steps"), "{msg}");
        assert!(msg.contains("step 9"), "{msg}");

        let mut report = record.report.clone();
        report.dropped = 3;
        assert!(divergence(&record, &report, &record.stdout).unwrap().contains("3 oldest steps dropped"));

        let mut report = record.report.clone();
        report.ended = "a panic: trap".into();
        assert!(divergence(&record, &report, &record.stdout).unwrap().contains("end of the run"));

        assert!(divergence(&record, &record.report, &["1".into(), "extra".into()])
            .unwrap()
            .contains("output line 2"));
        assert!(divergence(&record, &record.report, &[])
            .unwrap()
            .contains("output line 1"));
    }
}
