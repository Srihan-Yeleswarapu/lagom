import { test } from "node:test";
import assert from "node:assert/strict";
import {
  MemoryStorage,
  flushAsync,
  installFakeEditor,
  installPageGlobals,
  makePage,
  registerPageStubs,
} from "./pages-harness.mjs";
import { createProgressStore } from "../src/progress.js";

registerPageStubs();
const { createPlayground } = await import("../src/playground.js");

function makeEngine({ busy = false } = {}) {
  const engine = {
    busy,
    checks: [],
    runs: [],
    stops: 0,
    answers: [],
    endInputs: 0,
    answerResult: true,
    endInputResult: true,
    check(source) {
      engine.checks.push(source);
      return new Promise((resolve) => engine.pendingChecks.push({ source, resolve }));
    },
    run(source, options) {
      engine.runs.push({ source, options });
      return new Promise((resolve) => engine.pendingRuns.push({ source, options, resolve }));
    },
    stop() {
      engine.stops += 1;
      return true;
    },
    answer(text) {
      engine.answers.push(text);
      return engine.answerResult;
    },
    endInput() {
      engine.endInputs += 1;
      return engine.endInputResult;
    },
    pendingChecks: [],
    pendingRuns: [],
    async finishCheck(outcome) {
      engine.pendingChecks.shift().resolve(outcome);
      await flushAsync();
    },
    async finishRun(outcome) {
      engine.pendingRuns.shift().resolve(outcome);
      await flushAsync();
    },
  };
  return engine;
}

function diag(severity, line, column, offset, message, rendered = message, endOffset = undefined) {
  return {
    severity,
    start: { line, column, offset },
    end: endOffset === undefined ? null : { offset: endOffset },
    message,
    rendered,
  };
}

const SIGNALS = { crossOriginIsolated: undefined };

function setup(config = {}, { drafts = {}, busy = false } = {}) {
  const page = makePage();
  const storage = new MemoryStorage();
  const progress = createProgressStore(storage);
  for (const [id, text] of Object.entries(drafts)) progress.saveDraft(id, text);
  const env = installPageGlobals({
    documentMock: page.doc,
    storage,
    crossOriginIsolated: SIGNALS.crossOriginIsolated === true,
  });
  const factory = installFakeEditor();
  const engine = makeEngine({ busy });
  const attempts = [];
  const widget = createPlayground(
    { id: "p1", initialCode: "say 1\n", ...config },
    { engine, progress, onAttempt: () => attempts.push(1) },
  );
  const editor = factory.created[0];
  const root = widget.element;
  const node = (selector) => root.querySelector(selector);
  const askForm = node(".pg-ask");
  return {
    page,
    env,
    storage,
    progress,
    factory,
    editor,
    engine,
    attempts,
    widget,
    root,
    node,
    button: (cls) => node(`.${cls}`),
    status: node(".pg-status"),
    transcript: node(".pg-transcript"),
    problems: node(".pg-problems"),
    result: node(".pg-result"),
    note: node(".pg-note"),
    askForm,
    askLabel: node(".pg-ask-label"),
    askInput: askForm.querySelector("input"),
    sendButton: node(".pg-send"),
    endButton: node(".pg-end"),
  };
}

function transcriptLines(transcript) {
  return transcript.children.map((child) => child.textContent);
}

function transcriptClasses(transcript) {
  return transcript.children.map((child) => child.className);
}

// ---------------------------------------------------------------------------
// Structure, configuration, and the editor wiring
// ---------------------------------------------------------------------------

test("the playground builds its panels, buttons, and editor from the config", () => {
  const p = setup({ label: "My playground", heightHint: 14 });
  assert.equal(p.root.tagName, "section");
  assert.equal(p.root.className, "playground");
  assert.equal(p.root.getAttribute("aria-label"), "My playground");
  assert.equal(p.node(".pg-editor").style.height, "21em");
  assert.equal(p.editor.options.parent, p.node(".pg-editor"));
  assert.equal(p.editor.options.doc, "say 1\n");
  assert.equal(p.editor.options.editable, true);
  assert.equal(p.editor.options.label, "My playground");

  const run = p.button("pg-run");
  const check = p.button("pg-check");
  const stop = p.button("pg-stop");
  const reset = p.button("pg-reset");
  assert.equal(run.textContent, "Run");
  assert.equal(check.textContent, "Check");
  assert.equal(stop.textContent, "Stop");
  assert.equal(reset.textContent, "Reset to starter code");
  assert.equal(run.getAttribute("title"), "Run (Ctrl+Enter or Cmd+Enter)");
  assert.equal(run.hidden, false);
  assert.equal(check.hidden, false);
  assert.equal(reset.hidden, false);
  assert.equal(stop.disabled, true);
  assert.equal(p.problems.children[0].textContent, "Problems appear here once the code is checked.");
  assert.equal(p.transcript.children.length, 0);
  assert.equal(p.result.hidden, true);
  assert.equal(p.note.textContent, "");
  assert.equal(p.env.timers.pending.length, 1, "an automatic check is scheduled at start");
  assert.equal(p.env.timers.pending[0].at, 800);
});

test("defaults apply when the optional config fields are absent", () => {
  const p = setup({ label: undefined, heightHint: undefined });
  assert.equal(p.root.getAttribute("aria-label"), "Lagom playground");
  assert.equal(p.node(".pg-editor").style.height, "12em");
  assert.equal(p.editor.options.label, "Lagom code");
});

test("runMode controls which action buttons show and which key runs", async () => {
  const checkOnly = setup({ runMode: "check" });
  assert.equal(checkOnly.button("pg-check").hidden, false);
  assert.equal(checkOnly.button("pg-run").hidden, true);
  checkOnly.button("pg-check").click();
  await flushAsync();
  assert.equal(checkOnly.engine.checks.length, 1, "Check starts a check");
  assert.equal(checkOnly.engine.runs.length, 0);
  assert.deepEqual(checkOnly.attempts, [1]);

  const runOnly = setup({ runMode: "run" });
  assert.equal(runOnly.button("pg-run").hidden, false);
  assert.equal(runOnly.button("pg-check").hidden, true);
  runOnly.button("pg-run").click();
  await flushAsync();
  assert.equal(runOnly.engine.runs.length, 1, "Run starts a run");
  assert.equal(runOnly.engine.checks.length, 0);

  const both = setup();
  assert.equal(both.button("pg-run").hidden, false);
  assert.equal(both.button("pg-check").hidden, false);
  assert.equal(both.node(".pg-missing"), null);
});

test("editable false hides Reset and creates a read-only editor", () => {
  const p = setup({ editable: false });
  assert.equal(p.editor.options.editable, false);
  assert.equal(p.button("pg-reset").hidden, true);
  assert.equal(p.button("pg-run").hidden, false);
});

test("Ctrl/Cmd+Enter runs or checks according to runMode", async () => {
  const both = setup();
  both.editor.run();
  await flushAsync();
  assert.equal(both.engine.runs.length, 1);
  assert.equal(both.engine.checks.length, 0);

  const checkOnly = setup({ runMode: "check" });
  checkOnly.editor.run();
  await flushAsync();
  assert.equal(checkOnly.engine.checks.length, 1);
  assert.equal(checkOnly.engine.runs.length, 0);
});

test("the widget exposes getSource and focus", () => {
  const p = setup();
  assert.equal(p.widget.getSource(), "say 1\n");
  p.editor.edit("say 42\n");
  assert.equal(p.widget.getSource(), "say 42\n");
  assert.equal(p.editor.focusCount, 0);
  p.widget.focus();
  assert.equal(p.editor.focusCount, 1);
});

test("ask input ids increment for each playground", () => {
  const first = setup();
  const second = setup();
  const firstId = first.askForm.querySelector("input").getAttribute("id");
  const secondId = second.askForm.querySelector("input").getAttribute("id");
  assert.match(firstId, /^pg-ask-\d+$/);
  assert.match(secondId, /^pg-ask-\d+$/);
  assert.notEqual(firstId, secondId);
  assert.equal(Number(secondId.slice("pg-ask-".length)), Number(firstId.slice("pg-ask-".length)) + 1);
});

test("a saved draft opens in the editor with a note, and Reset restores the starter code", () => {
  const p = setup({ saveDraft: true }, { drafts: { p1: "say saved\n" } });
  assert.equal(p.editor.options.doc, "say saved\n");
  assert.equal(p.note.textContent, "Showing your saved edits. Reset to starter code to see the original.");
  p.button("pg-reset").click();
  assert.equal(p.editor.getText(), "say 1\n");
  assert.equal(p.editor.options.doc, "say saved\n", "the editor's original doc option is not mutated");
  assert.equal(p.progress.getDraft("p1"), null);
  assert.equal(p.note.textContent, "");
  assert.equal(p.status.textContent, "Reset to the starter code.");
});

// ---------------------------------------------------------------------------
// Automatic and manual checks
// ---------------------------------------------------------------------------

test("the automatic check waits for the typing pause, then shows diagnostics", async () => {
  const p = setup();
  const d = diag("error", 1, 1, 0, "bad", "error: bad", 3);
  p.env.timers.run(799);
  assert.equal(p.engine.checks.length, 0);
  p.env.timers.run(1);
  assert.equal(p.engine.checks.length, 1);
  assert.equal(p.engine.checks[0], "say 1\n");
  assert.deepEqual(p.attempts, [], "automatic checks do not count as attempts");
  await p.engine.finishCheck({ kind: "ok", diagnostics: [d] });

  assert.equal(p.status.textContent, "", "automatic checks do not change the status line");
  assert.equal(p.problems.children.length, 1);
  const item = p.problems.children[0];
  assert.equal(item.className, "pg-problem pg-error");
  const jump = item.querySelector(".pg-jump");
  assert.equal(jump.textContent, "error: line 1, column 1");
  assert.equal(item.querySelector(".pg-rendered").textContent, "error: bad");
  assert.deepEqual(p.editor.diagnostics, [{ from: 0, to: 3, severity: "error", message: "bad" }]);
  jump.click();
  assert.deepEqual(p.editor.jumps, [0]);
});

test("a clean automatic check shows No problems", async () => {
  const p = setup();
  p.env.timers.run(800);
  await p.engine.finishCheck({ kind: "ok", diagnostics: [] });
  assert.equal(p.problems.children.length, 1);
  assert.equal(p.problems.children[0].className, "pg-empty");
  assert.equal(p.problems.children[0].textContent, "No problems.");
  assert.deepEqual(p.editor.diagnostics, []);
});

test("an automatic check waits while the engine is busy, then tries again", async () => {
  const p = setup({}, { busy: true });
  p.env.timers.run(800);
  assert.equal(p.engine.checks.length, 0, "no check starts while the engine is busy");
  assert.equal(p.env.timers.pending.length, 1, "another check is scheduled");
  assert.equal(p.env.timers.pending[0].at, 1600);

  p.engine.busy = false;
  p.env.timers.run(800);
  assert.equal(p.engine.checks.length, 1);
  assert.equal(p.env.timers.pending.length, 0);
});

test("a superseded automatic check retries later; a superseded manual check tells the learner", async () => {
  const auto = setup();
  auto.env.timers.run(800);
  const pendingTimerCount = auto.env.timers.pending.length;
  auto.engine.pendingChecks.shift().resolve({ kind: "superseded" });
  await flushAsync();
  assert.equal(auto.env.timers.pending.length, pendingTimerCount + 1, "auto reschedules");
  assert.equal(auto.status.textContent, "");

  const manual = setup();
  manual.button("pg-check").click();
  await flushAsync();
  assert.equal(manual.status.textContent, "Checking…");
  assert.equal(manual.events, undefined);
  await manual.engine.finishCheck({ kind: "superseded", label: "Replaced by a newer run." });
  assert.equal(manual.status.textContent, "Replaced by a newer run. Check again.");
  assert.equal(manual.location, undefined);
});

test("a manual check reports problem counts with correct singular and plural wording", async () => {
  const one = setup();
  one.button("pg-check").click();
  await flushAsync();
  assert.deepEqual(one.attempts, [1]);
  assert.equal(one.status.textContent, "Checking…");
  await one.engine.finishCheck({
    kind: "ok",
    diagnostics: [diag("error", 1, 1, 0, "bad")],
  });
  assert.equal(one.status.textContent, "1 problem found.");

  const two = setup();
  two.button("pg-check").click();
  await flushAsync();
  await two.engine.finishCheck({
    kind: "ok",
    diagnostics: [diag("error", 1, 1, 0, "a"), diag("warning", 1, 2, 1, "b")],
  });
  assert.equal(two.status.textContent, "1 problem found.", "warnings do not count as problems");

  const twoErrors = setup();
  twoErrors.button("pg-check").click();
  await flushAsync();
  await twoErrors.engine.finishCheck({
    kind: "ok",
    diagnostics: [diag("error", 1, 1, 0, "a"), diag("error", 1, 2, 1, "b")],
  });
  assert.equal(twoErrors.status.textContent, "2 problems found.");

  const clean = setup();
  clean.button("pg-check").click();
  await flushAsync();
  await clean.engine.finishCheck({ kind: "ok", diagnostics: [diag("warning", 1, 1, 0, "w")] });
  assert.equal(clean.status.textContent, "No problems found.");
  assert.equal(clean.problems.children[0].className, "pg-problem pg-warning");
});

test("a check outcome of error or stopped reports that checking failed", async () => {
  const errored = setup();
  errored.button("pg-check").click();
  await flushAsync();
  await errored.engine.finishCheck({
    kind: "error",
    label: "The compiler could not run.",
    message: "wasm trap",
  });
  assert.equal(errored.status.textContent, "The compiler could not run.");
  assert.equal(errored.problems.children[0].textContent, "Could not check the code: The compiler could not run.");
  assert.equal(errored.result.hidden, false);
  assert.equal(errored.result.dataset.kind, "error");
  assert.equal(errored.result.querySelector(".pg-message").textContent, "wasm trap");

  const stopped = setup();
  stopped.button("pg-check").click();
  await flushAsync();
  await stopped.engine.finishCheck({ kind: "stopped", label: "Stopped by you." });
  assert.equal(stopped.status.textContent, "Stopped by you.");
  assert.equal(stopped.problems.children[0].textContent, "Could not check the code: Stopped by you.");
  assert.equal(stopped.result.hidden, true, "a stopped check does not show a result panel");
});

test("a manual check notices when the text changed while it was being checked", async () => {
  const p = setup();
  p.button("pg-check").click();
  await flushAsync();
  p.editor.edit("say 2\n");
  await p.engine.finishCheck({ kind: "ok", diagnostics: [diag("error", 1, 1, 0, "stale")] });
  assert.equal(p.status.textContent, "The code changed while it was being checked. Check again.");
  assert.equal(p.problems.children[0].textContent, "Problems update when you pause typing.");
  assert.deepEqual(p.editor.diagnostics, []);
});

test("an automatic check that is superseded or sees a change stays quiet", async () => {
  const p = setup();
  p.env.timers.run(800);
  p.editor.edit("say 2\n");
  await p.engine.finishCheck({ kind: "ok", diagnostics: [diag("error", 1, 1, 0, "stale")] });
  assert.equal(p.status.textContent, "");
  assert.deepEqual(p.editor.diagnostics, []);
  assert.equal(p.problems.children[0].textContent, "Problems update when you pause typing.");
});

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

test("running shows output, the result, and the status, and disables the controls while busy", async () => {
  const p = setup();
  const d = diag("warning", 1, 1, 0, "careful", "warning: careful", 2);
  p.button("pg-run").click();
  await flushAsync();
  assert.deepEqual(p.attempts, [1]);
  assert.equal(p.engine.runs.length, 1);
  assert.equal(p.engine.runs[0].source, "say 1\n");
  assert.deepEqual(p.engine.runs[0].options, { interactive: false, onAsk: p.engine.runs[0].options.onAsk });
  assert.equal(typeof p.engine.runs[0].options.onAsk, "function");
  assert.equal(p.status.textContent, "Running…");
  assert.equal(p.button("pg-run").disabled, true);
  assert.equal(p.button("pg-check").disabled, true);
  assert.equal(p.button("pg-reset").disabled, true);
  assert.equal(p.button("pg-stop").disabled, false);
  assert.equal(p.result.hidden, true);
  assert.deepEqual(transcriptLines(p.transcript), ["No output yet."]);

  await p.engine.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["hello", "world"],
    message: null,
    report: null,
    diagnostics: [d],
  });
  assert.deepEqual(transcriptLines(p.transcript), ["hello", "world"]);
  assert.deepEqual(transcriptClasses(p.transcript), ["pg-line pg-line-say", "pg-line pg-line-say"]);
  assert.equal(p.result.hidden, false);
  assert.equal(p.result.dataset.kind, "completed");
  assert.equal(p.result.children[0].tagName, "strong");
  assert.equal(p.result.children[0].textContent, "Finished.");
  assert.equal(p.result.querySelector(".pg-message"), null);
  assert.equal(p.result.querySelector(".pg-report"), null);
  assert.equal(p.status.textContent, "Finished.");
  assert.equal(p.problems.children.length, 1);
  assert.equal(p.problems.children[0].className, "pg-problem pg-warning");
  assert.equal(p.button("pg-run").disabled, false);
  assert.equal(p.button("pg-check").disabled, false);
  assert.equal(p.button("pg-reset").disabled, false);
  assert.equal(p.button("pg-stop").disabled, true);
});

test("the result panel includes the message and report when the outcome has them", async () => {
  const p = setup();
  p.button("pg-run").click();
  await flushAsync();
  await p.engine.finishRun({
    kind: "panicked",
    label: "Stopped with an error.",
    output: ["before"],
    message: "end of input",
    report: "report text",
    diagnostics: [],
  });
  assert.equal(p.result.dataset.kind, "panicked");
  assert.equal(p.result.querySelector(".pg-message").textContent, "end of input");
  assert.equal(p.result.querySelector(".pg-report").textContent, "report text");
  assert.equal(p.result.querySelector(".pg-report").tagName, "pre");
  assert.deepEqual(transcriptLines(p.transcript), ["before"]);
  assert.equal(p.problems.children[0].textContent, "No problems.");
});

test("every run kind that reached the program shows its output and diagnostics", async () => {
  for (const kind of ["completed", "compile-error", "panicked", "failed"]) {
    const p = setup();
    p.button("pg-run").click();
    await flushAsync();
    await p.engine.finishRun({
      kind,
      label: `label-${kind}`,
      output: [`out-${kind}`],
      message: null,
      report: null,
      diagnostics: [diag("error", 1, 1, 0, `diag-${kind}`)],
    });
    assert.equal(p.result.dataset.kind, kind);
    assert.equal(p.status.textContent, `label-${kind}`);
    assert.deepEqual(transcriptLines(p.transcript), [`out-${kind}`]);
    assert.equal(p.problems.children[0].className, "pg-problem pg-error", kind);
  }
});

test("a run outcome of error or stopped keeps the live output and skips the problem update", async () => {
  for (const kind of ["error", "stopped"]) {
    const p = setup();
    p.button("pg-run").click();
    await flushAsync();
    const onAsk = p.engine.runs[0].options.onAsk;
    onAsk({ prompt: "Name? ", transcript: "one\ntwo" });
    await p.engine.finishRun({
      kind,
      label: `label-${kind}`,
      output: ["ignored"],
      message: null,
      report: null,
      diagnostics: [diag("error", 1, 1, 0, "should not show")],
    });
    assert.equal(p.result.dataset.kind, kind, kind);
    assert.equal(p.status.textContent, `label-${kind}`);
    assert.equal(p.problems.children[0].textContent, "Problems appear here once the code is checked.");
    assert.deepEqual(p.editor.diagnostics, []);
    assert.ok(transcriptLines(p.transcript).includes("Name? "), kind);
    assert.ok(!transcriptLines(p.transcript).includes("ignored"), kind);
  }
});

test("a superseded run keeps what was typed so far and shows no result", async () => {
  const p = setup();
  p.button("pg-run").click();
  await flushAsync();
  const onAsk = p.engine.runs[0].options.onAsk;
  onAsk({ prompt: "Name? ", transcript: "before" });
  await p.engine.finishRun({
    kind: "superseded",
    label: "Replaced by a newer run.",
    output: ["should not show"],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.deepEqual(transcriptLines(p.transcript), ["before", "Name? "]);
  assert.equal(p.status.textContent, "Replaced by a newer run.");
  assert.equal(p.result.hidden, true);
  assert.equal(p.button("pg-run").disabled, false);
  assert.equal(p.button("pg-stop").disabled, true);
});

test("starting a run cancels a pending automatic check", async () => {
  const p = setup();
  assert.equal(p.env.timers.pending.length, 1);
  p.button("pg-run").click();
  await flushAsync();
  assert.equal(p.env.timers.pending.length, 0);
  assert.equal(p.engine.checks.length, 0);
});

test("Stop stops only a run this playground started", async () => {
  const p = setup();
  p.button("pg-stop").click();
  assert.equal(p.engine.stops, 0, "nothing to stop before a run starts");

  p.button("pg-run").click();
  await flushAsync();
  p.button("pg-stop").click();
  assert.equal(p.engine.stops, 1);
  await p.engine.finishRun({
    kind: "stopped",
    label: "Stopped by you.",
    output: [],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.equal(p.status.textContent, "Stopped by you.");
  p.button("pg-run").click();
  await flushAsync();
  assert.equal(p.engine.runs.length, 2, "sending a new request is allowed");
  assert.equal(p.engine.stops, 1);
});

// ---------------------------------------------------------------------------
// Interactive ask
// ---------------------------------------------------------------------------

test("an ask pauses the run, shows the prompt, and sending an answer resumes it", async () => {
  const p = setup({ inputMode: "ask", heightHint: 4 });
  assert.equal(p.node(".pg-editor").style.height, "6em");
  p.button("pg-run").click();
  await flushAsync();
  const options = p.engine.runs[0].options;
  assert.equal(options.interactive, true);

  options.onAsk({ prompt: "Name? ", transcript: "one\ntwo" });
  assert.deepEqual(transcriptLines(p.transcript), ["one", "two", "Name? "]);
  assert.deepEqual(transcriptClasses(p.transcript), [
    "pg-line pg-line-say",
    "pg-line pg-line-say",
    "pg-line pg-line-prompt",
  ]);
  assert.equal(p.askForm.hidden, false);
  assert.equal(p.askLabel.textContent, "Name? ");
  assert.equal(p.askInput.value, "");
  assert.equal(p.askInput.focused, true);
  assert.equal(
    p.status.textContent,
    "Waiting for your answer. Type it and press Send, or press No more input.",
  );

  p.askInput.value = "Ada";
  const submit = await p.askForm.dispatch("submit");
  assert.equal(submit.defaultPrevented, true);
  assert.deepEqual(p.engine.answers, ["Ada"]);
  assert.equal(p.askForm.hidden, true);
  assert.deepEqual(transcriptLines(p.transcript), ["one", "two", "Name? ", "› Ada"]);
  assert.equal(transcriptClasses(p.transcript)[3], "pg-line pg-line-answer");
  assert.equal(p.status.textContent, "Running…");
  assert.equal(p.status.focused, true);

  await p.engine.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["one", "two", "Name? ", "Hi Ada"],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.deepEqual(transcriptLines(p.transcript), [
    "one",
    "two",
    "Name? ",
    "› Ada",
    "Hi Ada",
  ]);
  assert.equal(p.askForm.hidden, true);
});

test("an answer that cannot be sent leaves the ask open and says why", async () => {
  const p = setup({ inputMode: "ask" });
  p.button("pg-run").click();
  await flushAsync();
  p.engine.runs[0].options.onAsk({ prompt: "? ", transcript: "" });
  p.engine.answerResult = false;
  p.askInput.value = "x".repeat(5000);
  await p.askForm.dispatch("submit");
  assert.equal(p.status.textContent, "Your answer could not be sent. Try a shorter answer.");
  assert.equal(p.askForm.hidden, false);
  assert.deepEqual(transcriptLines(p.transcript), ["? "]);
  assert.equal(p.engine.answers.length, 1);

  p.engine.answerResult = true;
  p.askInput.value = "short";
  await p.askForm.dispatch("submit");
  assert.equal(p.askForm.hidden, true);
  assert.deepEqual(p.engine.answers, ["x".repeat(5000), "short"]);
});

test("No more input ends the input and shows the end note", async () => {
  const p = setup({ inputMode: "ask" });
  p.button("pg-run").click();
  await flushAsync();
  p.engine.runs[0].options.onAsk({ prompt: "? ", transcript: "" });

  p.engine.endInputResult = false;
  p.endButton.click();
  assert.equal(p.engine.endInputs, 1);
  assert.equal(p.askForm.hidden, false);
  assert.equal(p.status.textContent, "Waiting for your answer. Type it and press Send, or press No more input.");

  p.engine.endInputResult = true;
  p.endButton.click();
  assert.equal(p.engine.endInputs, 2);
  assert.equal(p.askForm.hidden, true);
  assert.deepEqual(transcriptLines(p.transcript), [
    "? ",
    "No more input. The program needs another answer.",
  ]);
  assert.equal(transcriptClasses(p.transcript)[1], "pg-line pg-line-end");
  assert.equal(p.status.textContent, "Running…");
});

test("an ask with no earlier output shows only the prompt and live output splits on newlines", async () => {
  const p = setup({ inputMode: "ask" });
  p.button("pg-run").click();
  await flushAsync();
  p.engine.runs[0].options.onAsk({ prompt: "? ", transcript: "" });
  assert.deepEqual(transcriptLines(p.transcript), ["? "]);

  p.askInput.value = "a";
  await p.askForm.dispatch("submit");
  p.engine.runs[0].options.onAsk({ prompt: "Again? ", transcript: "line1\nline2" });
  assert.deepEqual(transcriptLines(p.transcript), ["? ", "› a", "line1", "line2", "Again? "]);
  assert.equal(p.engine.answers.length, 1);
});

test("scroll positions the transcript at the bottom after showing lines", async () => {
  const p = setup();
  p.transcript.scrollHeight = 120;
  p.button("pg-run").click();
  await flushAsync();
  assert.equal(p.transcript.scrollTop, 120);
  p.transcript.scrollHeight = 200;
  await p.engine.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["x"],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.equal(p.transcript.scrollTop, 200);
});

test("without cross-origin isolation an interactive run explains that typed input is off", async () => {
  SIGNALS.crossOriginIsolated = false;
  try {
    const p = setup({ inputMode: "ask" });
    p.button("pg-run").click();
    await flushAsync();
    assert.equal(
      p.status.textContent,
      "Running. Typed input is off here: start the page with scripts/serve-web.py.",
    );

    SIGNALS.crossOriginIsolated = true;
    const isolated = setup({ inputMode: "ask" });
    isolated.button("pg-run").click();
    await flushAsync();
    assert.equal(isolated.status.textContent, "Running…");
  } finally {
    SIGNALS.crossOriginIsolated = undefined;
  }
});

// ---------------------------------------------------------------------------
// Editing, drafts, Reset
// ---------------------------------------------------------------------------

test("editing clears diagnostics, shows the typing hint, and schedules a check", () => {
  const p = setup();
  p.editor.setText("say 2\n");
  p.editor.diagnostics = [{ from: 0, to: 1 }];
  p.editor.edit("say 2\n");
  assert.deepEqual(p.editor.diagnostics, []);
  assert.equal(p.problems.children[0].textContent, "Problems update when you pause typing.");
  assert.equal(p.env.timers.pending.length, 1);
  p.env.timers.run(799);
  assert.equal(p.engine.checks.length, 0);
  p.env.timers.run(1);
  assert.equal(p.engine.checks.length, 1, "the check runs after the 800ms pause");
  assert.equal(p.engine.checks[0], "say 2\n");
});

test("each edit restarts the check delay", () => {
  const p = setup();
  p.env.timers.run(500);
  p.editor.edit("say 2\n");
  p.env.timers.run(799);
  assert.equal(p.engine.checks.length, 0);
  p.env.timers.run(1);
  assert.equal(p.engine.checks.length, 1);
  assert.equal(p.engine.checks[0], "say 2\n");
});

test("a draft is saved after the typing pause and removed when the code returns to the starter", () => {
  const p = setup({ saveDraft: true });
  p.editor.edit("say 2\n");
  assert.equal(p.progress.getDraft("p1"), null);
  p.env.timers.run(399);
  assert.equal(p.progress.getDraft("p1"), null);
  p.env.timers.run(1);
  assert.equal(p.progress.getDraft("p1"), "say 2\n");

  p.editor.edit("say 3\n");
  p.editor.edit("say 4\n");
  p.env.timers.run(400);
  assert.equal(p.progress.getDraft("p1"), "say 4\n", "only the latest text is saved");

  p.editor.edit("say 1\n");
  p.env.timers.run(400);
  assert.equal(p.progress.getDraft("p1"), null, "matching the starter code clears the draft");
});

test("leaving the page saves a pending draft immediately", () => {
  const p = setup({ saveDraft: true });
  assert.equal(p.env.window.pagehideCount(), 1);
  p.env.window.dispatchPagehide();
  assert.equal(p.progress.getDraft("p1"), null, "no pending draft: nothing is saved");

  p.editor.edit("say 9\n");
  p.env.window.dispatchPagehide();
  assert.equal(p.progress.getDraft("p1"), "say 9\n");
  p.editor.edit("say 1\n");
  p.env.window.dispatchPagehide();
  assert.equal(p.progress.getDraft("p1"), null);
});

test("no draft is stored when saving is off, the editor is read-only, or there is no store", () => {
  const off = setup({ saveDraft: false });
  off.editor.edit("say 2\n");
  off.env.timers.run(400);
  assert.equal(off.progress.getDraft("p1"), null);
  assert.equal(off.env.timers.pending.length, 1, "only the check timer remains");

  const readOnly = setup({ saveDraft: true, editable: false });
  readOnly.editor.edit("say 2\n");
  readOnly.env.timers.run(400);
  assert.equal(readOnly.progress.getDraft("p1"), null);
  assert.equal(readOnly.env.window.pagehideCount(), 0);
});

test("Reset clears the draft, timers, result, transcript, and status, and schedules a check", async () => {
  const p = setup({ saveDraft: true });
  p.button("pg-run").click();
  await flushAsync();
  await p.engine.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["hi"],
    message: null,
    report: null,
    diagnostics: [],
  });
  p.editor.edit("say 2\n");
  assert.equal(p.result.hidden, false);
  p.button("pg-reset").click();
  assert.equal(p.editor.getText(), "say 1\n");
  assert.equal(p.progress.getDraft("p1"), null);
  assert.equal(p.result.hidden, true);
  assert.deepEqual(transcriptLines(p.transcript), ["No output yet."]);
  assert.equal(p.status.textContent, "Reset to the starter code.");
  assert.equal(p.env.timers.pending.length, 1, "a new check is scheduled");
  assert.equal(p.env.timers.pending[0].at, 800);
  p.env.timers.run(400);
  assert.equal(p.progress.getDraft("p1"), null, "a pending draft timer was cancelled");
  p.env.timers.run(400);
  assert.equal(p.engine.checks.length, 1);
  assert.equal(p.engine.checks[0], "say 1\n");
});

test("Reset is ignored while this playground has a run in progress", async () => {
  const p = setup();
  p.button("pg-run").click();
  await flushAsync();
  p.editor.setText("say edited\n");
  p.button("pg-reset").click();
  assert.equal(p.editor.getText(), "say edited\n");
  assert.equal(p.status.textContent, "Running…");
  assert.equal(p.button("pg-run").disabled, true);
  assert.equal(p.progress.getDraft("p1"), null);
  await p.engine.finishRun({
    kind: "completed",
    label: "Finished.",
    output: [],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.equal(p.status.textContent, "Finished.");
});
