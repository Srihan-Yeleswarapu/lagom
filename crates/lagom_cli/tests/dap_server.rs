// Copyright (c) 2026 Srihan Yeleswarapu.
// Source available under the Lagom License (LICENSE.md).

//! `lagom debug --dap` end to end, over real stdio: the initialize →
//! launch → setBreakpoints → configurationDone conversation, stopped events,
//! stack/scopes/variables, instruction stepping, streamed output, and a
//! compile failure arriving as a DAP `output` event plus a non-zero exit.

use std::fs;
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn write(src: &str) -> std::path::PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("lagom_dap_{}_{}.lagom", std::process::id(), n));
    fs::write(&path, src).expect("write the debugged program");
    path
}

struct Session {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    next_seq: i64,
}

impl Session {
    fn start(path: &std::path::Path) -> Session {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lagom"))
            .arg("debug")
            .arg("--dap")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lagom debug --dap");
        let stdout = child.stdout.take().expect("adapter stdout");
        Session {
            child,
            reader: BufReader::new(stdout),
            next_seq: 1,
        }
    }

    fn write(&mut self, body: &Value) {
        let text = body.to_string();
        let stdin = self.child.stdin.as_mut().expect("adapter stdin");
        let _ = write!(stdin, "Content-Length: {}\r\n\r\n{}", text.len(), text);
        stdin.flush().expect("flush a DAP message");
    }

    fn request(&mut self, command: &str, arguments: Value) -> i64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.write(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }));
        seq
    }

    fn read_message(&mut self) -> Value {
        let mut length = None;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.reader.read_line(&mut line).expect("read a DAP header");
            assert!(n > 0, "the adapter closed stdout mid-session");
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                break;
            }
            if let Some(value) = trimmed.strip_prefix("Content-Length: ") {
                length = value.trim().parse::<usize>().ok();
            }
        }
        let mut body = vec![0u8; length.expect("a Content-Length header")];
        self.reader
            .read_exact(&mut body)
            .expect("read the DAP body");
        serde_json::from_slice(&body).expect("the adapter speaks JSON")
    }

    /// The response to `seq`, skipping any events that arrive first.
    fn response(&mut self, seq: i64) -> Value {
        loop {
            let message = self.read_message();
            if message["type"].as_str() == Some("response")
                && message["request_seq"].as_i64() == Some(seq)
            {
                return message;
            }
        }
    }

    /// The next event named `event`, skipping anything else.
    fn event(&mut self, event: &str) -> Value {
        loop {
            let message = self.read_message();
            if message["type"].as_str() == Some("event") && message["event"].as_str() == Some(event)
            {
                return message;
            }
        }
    }

    fn initialize(&mut self) {
        let seq = self.request("initialize", json!({ "clientID": "lagom-test" }));
        let response = self.response(seq);
        assert_eq!(
            response["success"].as_bool(),
            Some(true),
            "initialize succeeds: {response}"
        );
        assert_eq!(
            response["body"]["supportsConfigurationDoneRequest"].as_bool(),
            Some(true),
            "the adapter waits for configurationDone: {response}"
        );
        self.event("initialized");
    }

    fn wait(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.child.try_wait().expect("poll the adapter").is_some() {
                return;
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the adapter did not exit after terminated");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn variable<'a>(variables: &'a Value, name: &str) -> &'a Value {
    variables["body"]["variables"]
        .as_array()
        .expect("variables array")
        .iter()
        .find(|variable| variable["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("no variable named {name}: {variables}"))
}

#[test]
fn a_breakpoint_reports_the_frame_scope_and_values_then_continues() {
    let path = write("make score equal to 7\nsay score plus 1\n");
    let program = path.display().to_string();
    let mut session = Session::start(&path);
    session.initialize();

    let launch = session.request(
        "launch",
        json!({ "program": program, "stopOnEntry": false }),
    );
    assert_eq!(
        session.response(launch)["success"].as_bool(),
        Some(true),
        "launch succeeds"
    );

    let set = session.request(
        "setBreakpoints",
        json!({
            "source": { "path": program },
            "breakpoints": [{ "line": 2 }]
        }),
    );
    let set = session.response(set);
    assert_eq!(
        set["body"]["breakpoints"][0]["verified"].as_bool(),
        Some(true),
        "the breakpoint is verified: {set}"
    );

    let done = session.request("configurationDone", json!({}));
    assert_eq!(
        session.response(done)["success"].as_bool(),
        Some(true),
        "configurationDone succeeds"
    );
    let stopped = session.event("stopped");
    assert_eq!(
        stopped["body"]["reason"].as_str(),
        Some("breakpoint"),
        "the breakpoint is the stop reason: {stopped}"
    );
    let teaching = session.event("lagom/teaching");
    assert!(
        teaching["body"]["text"]
            .as_str()
            .map(|text| text.contains("new score = 7"))
            .unwrap_or(false),
        "the teaching pane names the new binding: {teaching}"
    );

    let threads = session.request("threads", json!({}));
    let threads = session.response(threads);
    assert_eq!(
        threads["body"]["threads"][0]["id"].as_i64(),
        Some(1),
        "one main thread: {threads}"
    );

    let stack = session.request("stackTrace", json!({ "threadId": 1 }));
    let stack = session.response(stack);
    assert_eq!(
        stack["body"]["stackFrames"][0]["line"].as_i64(),
        Some(2),
        "the frame points at the paused line: {stack}"
    );

    let scopes = session.request("scopes", json!({ "frameId": 1 }));
    let scopes = session.response(scopes);
    assert_eq!(
        scopes["body"]["scopes"][0]["variablesReference"].as_i64(),
        Some(1),
        "the Locals scope is addressable: {scopes}"
    );

    let variables = session.request("variables", json!({ "variablesReference": 1 }));
    let variables = session.response(variables);
    assert_eq!(
        variable(&variables, "score")["value"].as_str(),
        Some("7"),
        "the binding is visible at the breakpoint: {variables}"
    );

    let evaluate = session.request(
        "evaluate",
        json!({ "expression": "score", "frameId": 1, "context": "watch" }),
    );
    let evaluate = session.response(evaluate);
    assert_eq!(
        evaluate["body"]["result"].as_str(),
        Some("7"),
        "evaluate reads the paused local: {evaluate}"
    );

    let cont = session.request("continue", json!({ "threadId": 1 }));
    let cont = session.response(cont);
    assert_eq!(
        cont["body"]["allThreadsContinued"].as_bool(),
        Some(true),
        "continue resumes every thread: {cont}"
    );
    let output = session.event("output");
    assert_eq!(
        output["body"]["output"].as_str(),
        Some("8\n"),
        "program output streams as an output event: {output}"
    );
    let exited = session.event("exited");
    assert_eq!(
        exited["body"]["exitCode"].as_i64(),
        Some(0),
        "the completed program exits 0: {exited}"
    );
    session.event("terminated");
    session.wait();
    let _ = fs::remove_file(&path);
}

#[test]
fn a_task_body_breakpoint_reports_the_task_frame() {
    let path = write(concat!(
        "make messages equal to a channel of text\n",
        "start a task\n",
        "    make note equal to \"from task\"\n",
        "    send note to messages\n",
        "wait for all tasks\n",
        "say receive from messages\n",
    ));
    let program = path.display().to_string();
    let mut session = Session::start(&path);
    session.initialize();

    let launch = session.request(
        "launch",
        json!({ "program": program, "stopOnEntry": false }),
    );
    assert!(session.response(launch)["success"].as_bool() == Some(true));
    let set = session.request(
        "setBreakpoints",
        json!({
            "source": { "path": program },
            "breakpoints": [{ "line": 4 }]
        }),
    );
    assert!(session.response(set)["success"].as_bool() == Some(true));
    let done = session.request("configurationDone", json!({}));
    assert!(session.response(done)["success"].as_bool() == Some(true));

    let stopped = session.event("stopped");
    assert_eq!(
        stopped["body"]["reason"].as_str(),
        Some("breakpoint"),
        "the task-body breakpoint is the first stop: {stopped}"
    );
    let stack = session.request("stackTrace", json!({ "threadId": 1 }));
    let stack = session.response(stack);
    assert_eq!(
        stack["body"]["stackFrames"][0]["line"].as_i64(),
        Some(4),
        "the frame points into the task body, not the spawn: {stack}"
    );
    assert_eq!(
        stack["body"]["stackFrames"][0]["name"].as_str(),
        Some("a lambda in `main`"),
        "the synthetic task frame gets a student-facing label: {stack}"
    );
    let variables = session.request("variables", json!({ "variablesReference": 1 }));
    let variables = session.response(variables);
    assert_eq!(
        variable(&variables, "note")["value"].as_str(),
        Some("from task"),
        "the task's binding is visible: {variables}"
    );

    let cont = session.request("continue", json!({ "threadId": 1 }));
    assert!(session.response(cont)["success"].as_bool() == Some(true));
    let output = session.event("output");
    assert_eq!(output["body"]["output"].as_str(), Some("from task\n"));
    let exited = session.event("exited");
    assert_eq!(exited["body"]["exitCode"].as_i64(), Some(0));
    session.event("terminated");
    session.wait();
    let _ = fs::remove_file(&path);
}

#[test]
fn stop_on_entry_then_continue_then_instruction_step() {
    let path = write("make score equal to 7\nsay score plus 1\n");
    let program = path.display().to_string();
    let mut session = Session::start(&path);
    session.initialize();

    let launch = session.request("launch", json!({ "program": program, "stopOnEntry": true }));
    assert!(session.response(launch)["success"].as_bool() == Some(true));

    let set = session.request(
        "setBreakpoints",
        json!({
            "source": { "path": program },
            "breakpoints": [{ "line": 2 }]
        }),
    );
    assert!(session.response(set)["success"].as_bool() == Some(true));

    let done = session.request("configurationDone", json!({}));
    assert!(session.response(done)["success"].as_bool() == Some(true));

    let entry = session.event("stopped");
    assert_eq!(
        entry["body"]["reason"].as_str(),
        Some("entry"),
        "stopOnEntry stops before the first instruction: {entry}"
    );
    let stack = session.request("stackTrace", json!({ "threadId": 1 }));
    let stack = session.response(stack);
    assert_eq!(
        stack["body"]["stackFrames"][0]["line"].as_i64(),
        Some(1),
        "entry is line 1: {stack}"
    );

    let cont = session.request("continue", json!({ "threadId": 1 }));
    assert!(session.response(cont)["success"].as_bool() == Some(true));
    let breakpoint = session.event("stopped");
    assert_eq!(
        breakpoint["body"]["reason"].as_str(),
        Some("breakpoint"),
        "continue reaches the line-2 breakpoint: {breakpoint}"
    );

    let next = session.request("next", json!({ "threadId": 1 }));
    let next = session.response(next);
    assert_eq!(
        next["success"].as_bool(),
        Some(true),
        "next resumes the evaluator: {next}"
    );
    let step = session.event("stopped");
    assert_eq!(
        step["body"]["reason"].as_str(),
        Some("step"),
        "next reports a step stop: {step}"
    );

    let cont = session.request("continue", json!({ "threadId": 1 }));
    assert!(session.response(cont)["success"].as_bool() == Some(true));
    let output = session.event("output");
    assert_eq!(output["body"]["output"].as_str(), Some("8\n"));
    let exited = session.event("exited");
    assert_eq!(exited["body"]["exitCode"].as_i64(), Some(0));
    session.event("terminated");
    session.wait();
    let _ = fs::remove_file(&path);
}

#[test]
fn a_compile_failure_is_an_output_event_and_exit_1() {
    let path = write("make score equal to \"fifteen\"\nsay score plus 1\n");
    let program = path.display().to_string();
    let mut session = Session::start(&path);
    session.initialize();

    let launch = session.request("launch", json!({ "program": program }));
    assert_eq!(
        session.response(launch)["success"].as_bool(),
        Some(true),
        "launch reads the source; compilation happens at configurationDone"
    );

    let done = session.request("configurationDone", json!({}));
    assert!(session.response(done)["success"].as_bool() == Some(true));

    let output = session.event("output");
    let text = output["body"]["output"].as_str().expect("output text");
    assert_eq!(output["body"]["category"].as_str(), Some("stderr"));
    assert!(
        text.contains("ERROR") && text.contains("score"),
        "the teaching diagnostic arrives in the output event: {text}"
    );
    let exited = session.event("exited");
    assert_eq!(
        exited["body"]["exitCode"].as_i64(),
        Some(1),
        "a compile failure exits 1: {exited}"
    );
    session.event("terminated");
    session.wait();
    let _ = fs::remove_file(&path);
}
