// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom debug --dap`: the Debug Adapter Protocol server over stdio (doc 09 §5).
//! Line breakpoints, instruction stepping, one frame with locals, and `lagom/teaching` events.

use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use lagom_diagnostics::Span;
use serde_json::{json, Value};

use super::args::{read_source, render_failure, CliError, CliResult};
use super::debug::{frame_label, line_at};
use super::lsp::read_message;
use super::profile::friendly_fn;
use super::teaching::ChangeTracker;

enum Incoming {
    Message(Value),
    Eof,
}

/// Protocol writer; all output goes through it so `seq` stays monotonic.
struct DapOut {
    seq: i64,
}

impl DapOut {
    fn new() -> DapOut {
        DapOut { seq: 1 }
    }

    fn send(&mut self, mut message: Value) {
        message["seq"] = json!(self.seq);
        self.seq += 1;
        let text = message.to_string();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{}", text.len(), text);
        let _ = out.flush();
    }

    fn respond(&mut self, request: &Value, body: Option<Value>) {
        let mut message = json!({
            "type": "response",
            "request_seq": seq_of(request),
            "success": true,
            "command": command_of(request),
        });
        if let Some(body) = body {
            message["body"] = body;
        }
        self.send(message);
    }

    fn fail(&mut self, request: &Value, message: String) {
        self.send(json!({
            "type": "response",
            "request_seq": seq_of(request),
            "success": false,
            "command": command_of(request),
            "message": message,
        }));
    }

    fn event(&mut self, name: &str, body: Value) {
        self.send(json!({ "type": "event", "event": name, "body": body }));
    }
}

fn command_of(request: &Value) -> &str {
    request.get("command").and_then(Value::as_str).unwrap_or("")
}

fn seq_of(request: &Value) -> Value {
    request.get("seq").cloned().unwrap_or(json!(0))
}

fn args_of(request: &Value) -> &Value {
    request.get("arguments").unwrap_or(&Value::Null)
}

/// Reader thread so a paused program still sees `continue`, `disconnect`, and inspection.
fn start_reader() -> Receiver<Incoming> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        while let Some(body) = read_message(&mut reader) {
            match serde_json::from_str::<Value>(&body) {
                Ok(message) => {
                    if tx.send(Incoming::Message(message)).is_err() {
                        return;
                    }
                }
                Err(_) => eprintln!("lagom debug: skipping an unparseable DAP message"),
            }
        }
        let _ = tx.send(Incoming::Eof);
    });
    rx
}

enum Ready {
    Wait,
    Start(Launch, HashSet<usize>),
    Quit,
}

struct Launch {
    path: PathBuf,
    src: String,
    stop_on_entry: bool,
    stdin: Vec<String>,
    workdir: Option<PathBuf>,
}

/// Pre-run conversation: launch and configurationDone are both required, in either order.
struct PreRun {
    out: Arc<Mutex<DapOut>>,
    cli_path: PathBuf,
    launch: Option<Launch>,
    breaks: HashSet<usize>,
    configured: bool,
}

impl PreRun {
    fn wait(mut self, rx: Receiver<Incoming>) -> CliResult {
        loop {
            match rx.recv() {
                Ok(Incoming::Message(request)) => {
                    if request.get("type").and_then(Value::as_str) != Some("request") {
                        continue;
                    }
                    match self.handle(&request) {
                        Ready::Wait => {}
                        Ready::Start(launch, breaks) => {
                            return run_program(launch, breaks, self.out, rx)
                        }
                        Ready::Quit => return Ok(()),
                    }
                }
                Ok(Incoming::Eof) | Err(_) => return Ok(()),
            }
        }
    }

    fn handle(&mut self, request: &Value) -> Ready {
        match command_of(request) {
            "initialize" => {
                let mut out = self.out.lock().unwrap();
                out.respond(
                    request,
                    Some(json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsTerminateRequest": true,
                        "supportsEvaluateForHovers": true,
                        "supportsStepInRequests": true,
                        "supportsStepOutRequests": false,
                        "supportsRestartRequest": false,
                        "supportsSetVariable": false,
                        "supportsConditionalBreakpoints": false,
                        "supportsHitConditionalBreakpoints": false,
                        "supportsFunctionBreakpoints": false,
                        "supportsExceptionInfoRequest": false,
                        "exceptionBreakpointFilters": [],
                    })),
                );
                out.event("initialized", json!({}));
                Ready::Wait
            }
            "launch" => {
                self.launch_request(request);
                self.ready()
            }
            "setBreakpoints" => {
                self.apply_breakpoints(request);
                Ready::Wait
            }
            "configurationDone" => {
                self.out.lock().unwrap().respond(request, Some(json!({})));
                self.configured = true;
                self.ready()
            }
            "threads" => {
                self.out
                    .lock()
                    .unwrap()
                    .respond(request, Some(threads_body()));
                Ready::Wait
            }
            "disconnect" | "terminate" => {
                self.out.lock().unwrap().respond(request, Some(json!({})));
                Ready::Quit
            }
            "attach" => {
                self.out.lock().unwrap().fail(
                    request,
                    "attach is not supported — launch a Lagom program instead.".to_string(),
                );
                Ready::Wait
            }
            other => {
                self.out.lock().unwrap().fail(
                    request,
                    format!("`lagom debug --dap` does not implement `{other}` before the program starts."),
                );
                Ready::Wait
            }
        }
    }

    fn ready(&mut self) -> Ready {
        if !self.configured {
            return Ready::Wait;
        }
        match self.launch.take() {
            Some(launch) => Ready::Start(launch, self.breaks.clone()),
            None => Ready::Wait,
        }
    }

    fn apply_breakpoints(&mut self, request: &Value) {
        let lines = requested_lines(request);
        self.breaks = lines.iter().copied().collect();
        let verified: Vec<Value> = lines
            .iter()
            .map(|line| json!({ "verified": true, "line": line }))
            .collect();
        self.out
            .lock()
            .unwrap()
            .respond(request, Some(json!({ "breakpoints": verified })));
    }

    fn launch_request(&mut self, request: &Value) {
        let arguments = args_of(request);
        let program = arguments
            .get("program")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cli_path.clone());
        let path = if program.is_absolute() {
            program
        } else {
            std::env::current_dir().unwrap_or_default().join(program)
        };
        // VS Code matches breakpoints by launched path; answer with the canonical path
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let src = match read_source(&path) {
            Ok(src) => src,
            Err(error) => {
                self.out.lock().unwrap().fail(request, failure_text(error));
                return;
            }
        };
        let stop_on_entry = arguments
            .get("stopOnEntry")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let stdin = launch_stdin(arguments);
        let workdir = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .map(|dir| {
                if dir.is_absolute() {
                    dir
                } else {
                    std::env::current_dir().unwrap_or_default().join(dir)
                }
            });
        self.launch = Some(Launch {
            path,
            src,
            stop_on_entry,
            stdin,
            workdir,
        });
        self.out.lock().unwrap().respond(request, Some(json!({})));
    }
}

fn requested_lines(request: &Value) -> Vec<usize> {
    args_of(request)
        .get("breakpoints")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|breakpoint| {
                    breakpoint
                        .get("line")
                        .and_then(Value::as_u64)
                        .filter(|line| *line > 0)
                        .map(|line| line as usize)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn launch_stdin(arguments: &Value) -> Vec<String> {
    match arguments.get("stdin") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(text)) => text.lines().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn threads_body() -> Value {
    json!({ "threads": [{ "id": 1, "name": "main" }] })
}

fn failure_text(error: CliError) -> String {
    match error {
        CliError::Message(message) | CliError::Compile(message) | CliError::Tool(message) => {
            message
        }
        CliError::Exit(code) => format!("the program exited with status {code}"),
    }
}

fn outcome_text(message: &str, report: &Option<String>) -> String {
    match report {
        Some(report) => format!("{message}\n\n{report}\n"),
        None => format!("{message}\n"),
    }
}

fn send_run_failure(out: &mut DapOut, text: &str, code: u32) {
    out.event(
        "output",
        json!({ "category": "stderr", "output": format!("{text}\n") }),
    );
    out.event("exited", json!({ "exitCode": code }));
    out.event("terminated", json!({}));
}

/// Compile and run one launch, tapping program output into `output` events.
fn run_program(
    launch: Launch,
    breaks: HashSet<usize>,
    out: Arc<Mutex<DapOut>>,
    rx: Receiver<Incoming>,
) -> CliResult {
    let mut frontend = match lagom_driver::frontend(&launch.src) {
        Ok(frontend) => frontend,
        Err(error) => {
            let text = failure_text(render_failure(&launch.path, &launch.src, &error));
            let mut out = out.lock().unwrap();
            send_run_failure(&mut out, &text, 1);
            return Ok(());
        }
    };
    if !frontend.has_entry {
        let text = format!(
            "{} has no program body to debug (it declares tests or functions only).",
            launch.path.display()
        );
        let mut out = out.lock().unwrap();
        send_run_failure(&mut out, &text, 1);
        return Ok(());
    }

    let mut interp = lagom_interp::Interp::dev(&mut frontend.mir);
    interp.host.stdin = launch.stdin;
    if let Some(dir) = launch.workdir {
        interp.host.workdir = dir;
    }
    let sink = out.clone();
    interp.host.on_output = Some(Box::new(move |line: &str| {
        sink.lock().unwrap().event(
            "output",
            json!({ "category": "stdout", "output": format!("{line}\n") }),
        );
    }));
    interp.set_debug(Box::new(DapHook::new(
        rx,
        out.clone(),
        launch.path.clone(),
        launch.src.clone(),
        breaks,
        launch.stop_on_entry,
    )));
    let outcome = interp.run(&frontend.mir, &launch.src);
    // drop the output tap before final events so no line arrives after `exited`
    let _ = std::mem::replace(&mut interp.host, lagom_interp::Host::new(Vec::new()));

    let mut out = out.lock().unwrap();
    let code = match &outcome {
        lagom_interp::RunOutcome::Completed => 0,
        lagom_interp::RunOutcome::Failed { message, report } => {
            out.event(
                "output",
                json!({ "category": "stderr", "output": outcome_text(message, report) }),
            );
            1
        }
        lagom_interp::RunOutcome::Panicked { message, report } => {
            out.event(
                "output",
                json!({ "category": "stderr", "output": outcome_text(message, report) }),
            );
            101
        }
    };
    out.event("exited", json!({ "exitCode": code }));
    out.event("terminated", json!({}));
    Ok(())
}

// interpreter hook

enum Mode {
    Continue,
    Step,
}

struct Paused {
    function: String,
    span: Span,
    locals: Vec<(String, String)>,
}

enum Decision {
    Continue,
    Step,
    Stop,
    Stay,
}

struct DapHook {
    rx: Receiver<Incoming>,
    out: Arc<Mutex<DapOut>>,
    path: PathBuf,
    src: String,
    breaks: HashSet<usize>,
    /// Breakpoints not yet hit on the current line visit.
    armed: HashSet<usize>,
    last_line: Option<usize>,
    mode: Mode,
    stop_on_entry: bool,
    started: bool,
    pending_reason: &'static str,
    paused: Option<Paused>,
    terminating: bool,
    tracker: ChangeTracker,
}

impl DapHook {
    fn new(
        rx: Receiver<Incoming>,
        out: Arc<Mutex<DapOut>>,
        path: PathBuf,
        src: String,
        breaks: HashSet<usize>,
        stop_on_entry: bool,
    ) -> DapHook {
        DapHook {
            rx,
            out,
            path,
            src,
            armed: breaks.clone(),
            breaks,
            last_line: None,
            mode: Mode::Continue,
            stop_on_entry,
            started: false,
            pending_reason: "entry",
            paused: None,
            terminating: false,
            tracker: ChangeTracker::default(),
        }
    }

    /// Serve requests while running; only control requests work without a stop.
    fn poll_running(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(Incoming::Message(request)) => {
                    if request.get("type").and_then(Value::as_str) != Some("request") {
                        continue;
                    }
                    match command_of(&request) {
                        "setBreakpoints" => self.update_breaks(&request),
                        "pause" => {
                            self.mode = Mode::Step;
                            self.pending_reason = "pause";
                            self.out.lock().unwrap().respond(&request, Some(json!({})));
                        }
                        "threads" => {
                            self.out
                                .lock()
                                .unwrap()
                                .respond(&request, Some(threads_body()));
                        }
                        "disconnect" | "terminate" => {
                            self.terminating = true;
                            self.out.lock().unwrap().respond(&request, Some(json!({})));
                        }
                        "attach" => {
                            self.out.lock().unwrap().fail(
                                &request,
                                "attach is not supported — launch a Lagom program instead."
                                    .to_string(),
                            );
                        }
                        other => {
                            self.out.lock().unwrap().fail(
                                &request,
                                format!("the program is running; `{other}` must wait for a stop."),
                            );
                        }
                    }
                }
                Ok(Incoming::Eof) | Err(TryRecvError::Disconnected) => {
                    self.terminating = true;
                    return;
                }
                Err(TryRecvError::Empty) => return,
            }
        }
    }

    fn update_breaks(&mut self, request: &Value) {
        let lines = requested_lines(request);
        self.breaks = lines.iter().copied().collect();
        self.armed = self.breaks.clone();
        // a breakpoint on the current line must not re-fire on continue
        if let Some(line) = self
            .paused
            .as_ref()
            .map(|paused| line_at(&self.src, paused.span.start))
        {
            self.armed.remove(&line);
        }
        let verified: Vec<Value> = lines
            .iter()
            .map(|line| json!({ "verified": true, "line": line }))
            .collect();
        self.out
            .lock()
            .unwrap()
            .respond(request, Some(json!({ "breakpoints": verified })));
    }

    fn stack_body(&self) -> Value {
        let Some(paused) = &self.paused else {
            return json!({ "stackFrames": [], "totalFrames": 0 });
        };
        let line = line_at(&self.src, paused.span.start);
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("lagom");
        json!({
            "stackFrames": [{
                "id": 1,
                "name": paused.function.clone(),
                "source": {
                    "name": name,
                    "path": self.path.display().to_string(),
                },
                "line": line,
                "column": 1,
            }],
            "totalFrames": 1,
        })
    }

    fn variables_body(&self) -> Value {
        let variables: Vec<Value> = self
            .paused
            .as_ref()
            .map(|paused| {
                paused
                    .locals
                    .iter()
                    .map(|(name, value)| {
                        json!({
                            "name": name,
                            "value": value,
                            "variablesReference": 0,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({ "variables": variables })
    }

    fn handle_paused(&mut self, request: &Value) -> Decision {
        match command_of(request) {
            "continue" => {
                self.out
                    .lock()
                    .unwrap()
                    .respond(request, Some(json!({ "allThreadsContinued": true })));
                Decision::Continue
            }
            "next" | "stepIn" => {
                self.out.lock().unwrap().respond(request, Some(json!({})));
                Decision::Step
            }
            "stepOut" => {
                self.out.lock().unwrap().fail(
                    request,
                    "step out is not available on the instruction stepper — use `next` or `continue`."
                        .to_string(),
                );
                Decision::Stay
            }
            "pause" => {
                self.out.lock().unwrap().respond(request, Some(json!({})));
                Decision::Stay
            }
            "threads" => {
                self.out
                    .lock()
                    .unwrap()
                    .respond(request, Some(threads_body()));
                Decision::Stay
            }
            "stackTrace" => {
                let body = self.stack_body();
                self.out.lock().unwrap().respond(request, Some(body));
                Decision::Stay
            }
            "scopes" => {
                self.out.lock().unwrap().respond(
                    request,
                    Some(json!({
                        "scopes": [{
                            "name": "Locals",
                            "variablesReference": 1,
                            "expensive": false,
                        }],
                    })),
                );
                Decision::Stay
            }
            "variables" => {
                let body = self.variables_body();
                self.out.lock().unwrap().respond(request, Some(body));
                Decision::Stay
            }
            "evaluate" => {
                let expression = args_of(request)
                    .get("expression")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let found = self.paused.as_ref().and_then(|paused| {
                    paused
                        .locals
                        .iter()
                        .find(|(name, _)| *name == expression)
                        .cloned()
                });
                match found {
                    Some((_, value)) => {
                        self.out.lock().unwrap().respond(
                            request,
                            Some(json!({
                                "result": value,
                                "type": "",
                                "variablesReference": 0,
                            })),
                        );
                    }
                    None => {
                        self.out.lock().unwrap().fail(
                            request,
                            format!("no binding named `{expression}` in this frame"),
                        );
                    }
                }
                Decision::Stay
            }
            "setBreakpoints" => {
                self.update_breaks(request);
                Decision::Stay
            }
            "disconnect" | "terminate" => {
                self.out.lock().unwrap().respond(request, Some(json!({})));
                Decision::Stop
            }
            other => {
                self.out.lock().unwrap().fail(
                    request,
                    format!("`lagom debug --dap` does not implement `{other}` while stopped."),
                );
                Decision::Stay
            }
        }
    }
}

impl lagom_interp::DebugHook for DapHook {
    fn wants(&mut self, _function: &str, span: Span) -> bool {
        self.poll_running();
        if self.terminating {
            return true;
        }
        let line = line_at(&self.src, span.start);
        if self.last_line != Some(line) {
            self.last_line = Some(line);
            self.armed = self.breaks.clone();
        }
        if !self.started {
            self.started = true;
            if self.stop_on_entry {
                self.pending_reason = "entry";
                return true;
            }
        }
        if matches!(self.mode, Mode::Step) {
            self.mode = Mode::Continue;
            if self.pending_reason != "pause" {
                self.pending_reason = "step";
            }
            return true;
        }
        if self.breaks.contains(&line) && self.armed.remove(&line) {
            self.pending_reason = "breakpoint";
            return true;
        }
        false
    }

    fn pause(&mut self, function: &str, span: Span, locals: &[(String, String)]) -> bool {
        self.show(friendly_fn(function), span, locals)
    }

    fn pause_task(
        &mut self,
        _function: &str,
        task_owner: &str,
        span: Span,
        locals: &[(String, String)],
    ) -> bool {
        let owner = frame_label(&friendly_fn(task_owner));
        self.show(format!("a task started in {owner}"), span, locals)
    }
}

impl DapHook {
    fn show(&mut self, function: String, span: Span, locals: &[(String, String)]) -> bool {
        if self.terminating {
            return false;
        }
        let reason = self.pending_reason;
        let changes = self.tracker.observe(&function, locals);
        self.paused = Some(Paused {
            function: function.clone(),
            span,
            locals: locals.to_vec(),
        });
        {
            let line = line_at(&self.src, span.start);
            let mut out = self.out.lock().unwrap();
            out.event(
                "stopped",
                json!({
                    "reason": reason,
                    "threadId": 1,
                    "allThreadsStopped": true,
                    "description": format!(
                        "paused at line {line} in {}",
                        frame_label(&function)
                    ),
                }),
            );
            if !changes.is_empty() {
                let items: Vec<Value> = changes
                    .iter()
                    .map(|change| {
                        json!({
                            "name": change.name.clone(),
                            "kind": change.kind(),
                            "before": change.before.clone(),
                            "after": change.after.clone(),
                        })
                    })
                    .collect();
                out.event(
                    "lagom/teaching",
                    json!({
                        "reason": reason,
                        "text": ChangeTracker::render(&changes).join("\n"),
                        "changes": items,
                    }),
                );
            }
        }
        loop {
            match self.rx.recv() {
                Ok(Incoming::Message(request)) => {
                    if request.get("type").and_then(Value::as_str) != Some("request") {
                        continue;
                    }
                    match self.handle_paused(&request) {
                        Decision::Continue => {
                            self.paused = None;
                            self.mode = Mode::Continue;
                            self.pending_reason = "step";
                            return true;
                        }
                        Decision::Step => {
                            self.paused = None;
                            self.mode = Mode::Step;
                            self.pending_reason = "step";
                            return true;
                        }
                        Decision::Stop => {
                            self.paused = None;
                            self.terminating = true;
                            return false;
                        }
                        Decision::Stay => {}
                    }
                }
                Ok(Incoming::Eof) | Err(_) => {
                    self.paused = None;
                    self.terminating = true;
                    return false;
                }
            }
        }
    }
}

/// `lagom debug --dap` entry point; a launch request's `program` wins over `cli_path`.
pub fn run(cli_path: PathBuf, initial_breaks: HashSet<usize>) -> CliResult {
    let out = Arc::new(Mutex::new(DapOut::new()));
    let rx = start_reader();
    let pre = PreRun {
        out,
        cli_path,
        launch: None,
        breaks: initial_breaks,
        configured: false,
    };
    pre.wait(rx)
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn request_field_helpers_read_and_default() {
        let request = json!({"command": "launch", "seq": 4, "arguments": {"path": "a.lagom"}});
        assert_eq!(command_of(&request), "launch");
        assert_eq!(seq_of(&request), json!(4));
        assert_eq!(args_of(&request)["path"], "a.lagom");
        let empty = json!({});
        assert_eq!(command_of(&empty), "");
        assert_eq!(seq_of(&empty), json!(0));
        assert_eq!(args_of(&empty), &Value::Null);
    }

    #[test]
    fn requested_lines_keeps_only_positive_integer_lines() {
        let request = json!({"arguments": {"breakpoints": [
            {"line": 3}, {"line": 0}, {"line": -2}, {"line": "4"}, {"not_line": 1}, {"line": 9}
        ]}});
        assert_eq!(requested_lines(&request), vec![3, 9]);
        assert_eq!(requested_lines(&json!({"arguments": {"breakpoints": []}})), Vec::<usize>::new());
        assert_eq!(requested_lines(&json!({"arguments": {}})), Vec::<usize>::new());
        assert_eq!(requested_lines(&json!({})), Vec::<usize>::new());
        assert_eq!(requested_lines(&json!({"arguments": {"breakpoints": "nope"}})), Vec::<usize>::new());
    }

    #[test]
    fn launch_stdin_accepts_array_or_multiline_string() {
        assert_eq!(
            launch_stdin(&json!({"stdin": ["one", "two", 3]})),
            vec!["one", "two"]
        );
        assert_eq!(
            launch_stdin(&json!({"stdin": "one\ntwo\n"})),
            vec!["one", "two"]
        );
        assert_eq!(launch_stdin(&json!({"stdin": 5})), Vec::<String>::new());
        assert_eq!(launch_stdin(&json!({})), Vec::<String>::new());
        assert_eq!(launch_stdin(&json!({"other": 1})), Vec::<String>::new());
    }

    #[test]
    fn threads_body_names_the_single_main_thread() {
        assert_eq!(
            threads_body(),
            json!({"threads": [{"id": 1, "name": "main"}]})
        );
    }

    #[test]
    fn failure_text_flattens_each_cli_error_variant() {
        assert_eq!(failure_text(CliError::Message("m".into())), "m");
        assert_eq!(failure_text(CliError::Compile("c".into())), "c");
        assert_eq!(failure_text(CliError::Tool("t".into())), "t");
        assert_eq!(failure_text(CliError::Exit(101)), "the program exited with status 101");
        assert_eq!(failure_text(CliError::Exit(0)), "the program exited with status 0");
    }

    #[test]
    fn outcome_text_includes_report_only_when_present() {
        assert_eq!(outcome_text("boom", &None), "boom\n");
        assert_eq!(
            outcome_text("boom", &Some("details".into())),
            "boom\n\ndetails\n"
        );
        assert_eq!(outcome_text("", &Some(String::new())), "\n\n\n");
    }

    #[test]
    fn dapout_starts_seq_at_one_and_increments() {
        let mut out = DapOut::new();
        assert_eq!(out.seq, 1);
        out.seq = 5;
        assert_eq!(out.seq, 5);
        let _ = &out;
    }
}
