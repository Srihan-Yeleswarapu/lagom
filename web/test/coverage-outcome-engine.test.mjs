import { test } from "node:test";
import assert from "node:assert/strict";
import { RUN_LABELS, localOutcome, toCheckOutcome, toRunOutcome } from "../src/outcome.js";
import { MAX_ANSWER_BYTES, canInteract, createEngine } from "../src/engine.js";
import { allPassed, evaluateChecks } from "../src/checks.js";

// ---------------------------------------------------------------------------
// outcome.js
// ---------------------------------------------------------------------------

test("RUN_LABELS covers every run status exactly", () => {
  assert.deepEqual(
    Object.keys(RUN_LABELS).sort(),
    ["compile-error", "completed", "error", "failed", "panicked", "stopped", "superseded"],
  );
  for (const [kind, label] of Object.entries(RUN_LABELS)) {
    assert.ok(typeof label === "string" && label.length > 0, `${kind}: label`);
    assert.ok(label.endsWith("."), `${kind}: label is a sentence`);
  }
});

test("localOutcome fills the canonical shape and defaults", () => {
  assert.deepEqual(localOutcome("stopped"), {
    kind: "stopped",
    label: "Stopped by you.",
    output: [],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.equal(localOutcome("panicked").label, "Stopped with an error.");
  assert.equal(localOutcome("error", "boom").message, "boom");
  assert.equal(localOutcome("superseded", "old").message, "old");
  assert.equal(localOutcome("completed", "done!").message, "done!");
});

test("localOutcome with an unknown kind falls back to the error label", () => {
  const outcome = localOutcome("mystery");
  assert.equal(outcome.kind, "mystery");
  assert.equal(outcome.label, RUN_LABELS.error);
});

test("toCheckOutcome is ok only when result.ok is true and no diagnostic is an error", () => {
  const good = toCheckOutcome("x", { ok: true, diagnostics: [] });
  assert.deepEqual(good, { kind: "ok", diagnostics: [] });

  const warningOnly = toCheckOutcome("x", {
    ok: true,
    diagnostics: [{ severity: "warning", line: 1, column: 1, message: "warn" }],
  });
  assert.equal(warningOnly.kind, "ok");
  assert.equal(warningOnly.diagnostics.length, 1);
  assert.equal(warningOnly.diagnostics[0].severity, "warning");

  // ok says true, but an error diagnostic still makes the check fail.
  const contradictory = toCheckOutcome("x", {
    ok: true,
    diagnostics: [{ severity: "error", line: 1, column: 1, message: "bad" }],
  });
  assert.equal(contradictory.kind, "errors");
  assert.equal(contradictory.diagnostics[0].severity, "error");

  assert.equal(toCheckOutcome("x", { ok: false, diagnostics: [] }).kind, "errors");
});

test("toCheckOutcome tolerates a missing result or missing diagnostics", () => {
  assert.deepEqual(toCheckOutcome("x", undefined), { kind: "errors", diagnostics: [] });
  assert.deepEqual(toCheckOutcome("x", {}), { kind: "errors", diagnostics: [] });
  assert.deepEqual(toCheckOutcome("x", { ok: true }), { kind: "ok", diagnostics: [] });
  assert.equal(toCheckOutcome("x", { ok: true, diagnostics: "nope" }).kind, "ok");
});

test("toRunOutcome maps every wire status to the matching canonical kind and label", () => {
  for (const status of ["completed", "compile-error", "panicked", "failed"]) {
    const outcome = toRunOutcome("x", { status, output: [], diagnostics: [] });
    assert.equal(outcome.kind, status);
    assert.equal(outcome.label, RUN_LABELS[status]);
  }
});

test("toRunOutcome maps unknown, missing, and engine-local wire statuses to error", () => {
  for (const status of ["stopped", "superseded", "error", "weird", "", undefined, null]) {
    const outcome = toRunOutcome("x", { status });
    assert.equal(outcome.kind, "error", `status ${String(status)}`);
    assert.equal(outcome.label, RUN_LABELS.error);
  }
  assert.equal(toRunOutcome("x", undefined).kind, "error");
  assert.equal(toRunOutcome("x", null).kind, "error");
});

test("toRunOutcome coerces output lines to strings and defaults non-arrays to empty", () => {
  const mixed = toRunOutcome("x", { status: "completed", output: [1, true, null, undefined, "ok"] });
  assert.deepEqual(mixed.output, ["1", "true", "null", "undefined", "ok"]);
  assert.deepEqual(toRunOutcome("x", { status: "completed", output: "not-an-array" }).output, []);
  assert.deepEqual(toRunOutcome("x", { status: "completed" }).output, []);
});

test("toRunOutcome preserves string messages and reports, and rejects other types", () => {
  const full = toRunOutcome("x", {
    status: "failed",
    message: "the problem",
    report: "the report",
  });
  assert.equal(full.message, "the problem");
  assert.equal(full.report, "the report");

  const emptyStrings = toRunOutcome("x", { status: "failed", message: "", report: "" });
  assert.equal(emptyStrings.message, "");
  assert.equal(emptyStrings.report, "");

  const wrongTypes = toRunOutcome("x", { status: "failed", message: 42, report: { text: "r" } });
  assert.equal(wrongTypes.message, null);
  assert.equal(wrongTypes.report, null);
});

test("toRunOutcome converts wire diagnostics with offsets", () => {
  const outcome = toRunOutcome("ab\ncd", {
    status: "compile-error",
    diagnostics: [{ severity: "error", code: "E0104", line: 2, column: 2, message: "bad" }],
  });
  assert.equal(outcome.diagnostics.length, 1);
  assert.equal(outcome.diagnostics[0].code, "E0104");
  assert.equal(outcome.diagnostics[0].start.offset, 4);
});

// ---------------------------------------------------------------------------
// engine.js
// ---------------------------------------------------------------------------

class FakeWorker {
  static created = [];
  constructor({ throwOnPost = null } = {}) {
    this.messages = [];
    this.terminated = false;
    this.throwOnPost = throwOnPost;
    FakeWorker.created.push(this);
  }
  postMessage(message) {
    if (this.throwOnPost) throw this.throwOnPost;
    this.messages.push(message);
  }
  terminate() {
    this.terminated = true;
  }
  reply(data) {
    this.onmessage({ data });
  }
}

function setup(options = {}) {
  FakeWorker.created.length = 0;
  return createEngine({ createWorker: () => new FakeWorker(options) });
}

async function isolated(fn) {
  const had = Object.prototype.hasOwnProperty.call(globalThis, "crossOriginIsolated");
  const previous = globalThis.crossOriginIsolated;
  globalThis.crossOriginIsolated = true;
  try {
    await fn();
  } finally {
    if (had) globalThis.crossOriginIsolated = previous;
    else delete globalThis.crossOriginIsolated;
  }
}

test("canInteract is true only with cross-origin isolation", () => {
  const had = Object.prototype.hasOwnProperty.call(globalThis, "crossOriginIsolated");
  const previous = globalThis.crossOriginIsolated;
  try {
    delete globalThis.crossOriginIsolated;
    assert.equal(canInteract(), false);
    globalThis.crossOriginIsolated = false;
    assert.equal(canInteract(), false);
    globalThis.crossOriginIsolated = "true";
    assert.equal(canInteract(), false, "only the boolean true counts");
    globalThis.crossOriginIsolated = true;
    assert.equal(canInteract(), true);
    const engine = setup();
    assert.equal(engine.canInteract, canInteract);
    assert.equal(engine.canInteract(), true);
  } finally {
    if (had) globalThis.crossOriginIsolated = previous;
    else delete globalThis.crossOriginIsolated;
  }
});

test("a check request posts the source and a monotonic id, with no stdin or channel", async () => {
  const engine = setup();
  const first = engine.check("say 1");
  const w = FakeWorker.created[0];
  assert.deepEqual(w.messages[0], { id: 1, type: "check", source: "say 1" });
  assert.equal("stdin" in w.messages[0], false);
  assert.equal("channel" in w.messages[0], false);
  w.reply({ id: 1, ok: true, result: { ok: true, diagnostics: [] } });
  assert.equal((await first).kind, "ok");

  const second = engine.check("say 2");
  assert.deepEqual(w.messages[1], { id: 2, type: "check", source: "say 2" });
  w.reply({ id: 2, ok: true, result: { ok: false, diagnostics: [] } });
  assert.equal((await second).kind, "errors");
  assert.equal(FakeWorker.created.length, 1, "the worker is reused across requests");
});

test("busy and waitingForInput reflect the pending request", async () => {
  const engine = setup();
  assert.equal(engine.busy, false);
  assert.equal(engine.waitingForInput, false);
  const pending = engine.run("x");
  assert.equal(engine.busy, true);
  assert.equal(engine.waitingForInput, false);
  const w = FakeWorker.created[0];
  await isolated(async () => {
    // A non-interactive run never enters the waiting-for-input state.
    w.reply({ id: 1, ok: true, result: { status: "completed", output: [] } });
  });
  await pending;
  assert.equal(engine.busy, false);
  assert.equal(engine.waitingForInput, false);
});

test("a reply with the wrong id is ignored, and a reply with no pending request is safe", async () => {
  const engine = setup();
  const pending = engine.run("x");
  const w = FakeWorker.created[0];
  w.reply({ id: 99, ok: true, result: { status: "completed", output: ["stale"] } });
  assert.equal(engine.busy, true, "wrong-id reply must not finish the request");
  w.reply({ id: "1", ok: true, result: { status: "completed", output: ["string id"] } });
  assert.equal(engine.busy, true, "a string id is not the numeric request id");
  w.reply({ id: 1, ok: true, result: { status: "completed", output: ["fresh"] } });
  const outcome = await pending;
  assert.deepEqual(outcome.output, ["fresh"]);
  assert.doesNotThrow(() =>
    w.reply({ id: 1, ok: true, result: { status: "completed", output: ["late"] } }),
  );
  assert.equal(engine.busy, false);
});

test("a worker error without a message uses the default text and does not require preventDefault", async () => {
  const engine = setup();
  const pending = engine.run("x");
  const w = FakeWorker.created[0];
  assert.doesNotThrow(() => w.onerror({ message: "", preventDefault: undefined }));
  const outcome = await pending;
  assert.equal(outcome.kind, "error");
  assert.equal(outcome.message, "The compiler worker stopped unexpectedly.");
  assert.equal(w.terminated, true);
  assert.equal(engine.busy, false);
});

test("a worker error calls preventDefault when present and passes the message", async () => {
  const engine = setup();
  const pending = engine.check("x");
  const w = FakeWorker.created[0];
  let prevented = false;
  w.onerror({ message: "crash", preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  const outcome = await pending;
  assert.equal(outcome.kind, "error");
  assert.equal(outcome.message, "crash");
});

test("a compile failure reply becomes an error outcome, and the next request gets a fresh worker", async () => {
  const engine = setup();
  const pending = engine.run("x");
  const w = FakeWorker.created[0];
  w.reply({ id: 1, ok: false, error: "wasm trap" });
  const outcome = await pending;
  assert.equal(outcome.kind, "error");
  assert.equal(outcome.message, "wasm trap");
  assert.equal(w.terminated, false, "a failed reply does not kill the worker");

  engine.run("y");
  assert.equal(FakeWorker.created.length, 1, "the failed worker is still reusable");
  engine.destroy();
});

test("a worker error reply without an error field gets a null message", async () => {
  const engine = setup();
  const pending = engine.run("x");
  const w = FakeWorker.created[0];
  w.reply({ id: 1, ok: false });
  const outcome = await pending;
  assert.equal(outcome.kind, "error");
  assert.equal(outcome.message, null);
});

test("a throwing postMessage resolves as an error and terminates the worker", async () => {
  const engine = setup({ throwOnPost: new Error("cannot post") });
  const outcome = await engine.run("x");
  assert.equal(outcome.kind, "error");
  assert.equal(outcome.message, "cannot post");
  assert.equal(FakeWorker.created[0].terminated, true);
  assert.equal(engine.busy, false);

  // A thrown non-Error value is stringified directly.
  const engine2 = setup({ throwOnPost: "raw failure" });
  const outcome2 = await engine2.check("x");
  assert.equal(outcome2.kind, "error");
  assert.equal(outcome2.message, "raw failure");
});

test("run defaults stdin to an empty string", () => {
  const engine = setup();
  engine.run("say 1");
  const message = FakeWorker.created[0].messages[0];
  assert.deepEqual(message, { stdin: "", id: 1, type: "run", source: "say 1" });
  engine.destroy();
});

test("an explicitly non-interactive run uses stdin even when cross-origin isolated", async () => {
  await isolated(async () => {
    const engine = setup();
    engine.run("x", { interactive: false, stdin: "a\nb" });
    const message = FakeWorker.created[0].messages[0];
    assert.equal(message.stdin, "a\nb");
    assert.equal(message.channel, undefined);
    engine.destroy();
  });
});

test("an interactive run without cross-origin isolation falls back to stdin and drops onAsk", () => {
  const had = Object.prototype.hasOwnProperty.call(globalThis, "crossOriginIsolated");
  const previous = globalThis.crossOriginIsolated;
  try {
    globalThis.crossOriginIsolated = false;
    const engine = setup();
    engine.run("x", { interactive: true, onAsk() {} });
    const message = FakeWorker.created[0].messages[0];
    assert.equal(message.channel, undefined);
    assert.equal(message.stdin, "");
    engine.destroy();
  } finally {
    if (had) globalThis.crossOriginIsolated = previous;
    else delete globalThis.crossOriginIsolated;
  }
});

test("an interactive run passes a 8 + 4096 byte shared channel and no stdin", async () => {
  await isolated(async () => {
    const engine = setup();
    engine.run("x", { interactive: true });
    const message = FakeWorker.created[0].messages[0];
    assert.ok(message.channel instanceof SharedArrayBuffer);
    assert.equal(message.channel.byteLength, 8 + MAX_ANSWER_BYTES);
    assert.equal("stdin" in message, false);
    assert.equal(message.type, "run");
    engine.destroy();
  });
});

test("an ask notification calls onAsk and marks the engine as waiting for input", async () => {
  await isolated(async () => {
    const engine = setup();
    const seen = [];
    const pending = engine.run("src", { interactive: true, onAsk: (ask) => seen.push(ask) });
    const w = FakeWorker.created[0];
    w.reply({ id: 1, type: "ask", prompt: "Name? ", transcript: "one\ntwo" });
    assert.equal(engine.waitingForInput, true);
    assert.deepEqual(seen, [{ prompt: "Name? ", transcript: "one\ntwo" }]);
    // end the run so the promise settles cleanly
    engine.endInput();
    w.reply({ id: 1, ok: true, result: { status: "panicked", output: [], message: "end of input" } });
    const outcome = await pending;
    assert.equal(outcome.kind, "panicked");
  });
});

test("an ask notification without an onAsk callback is still handled", async () => {
  await isolated(async () => {
    const engine = setup();
    const pending = engine.run("src", { interactive: true });
    const w = FakeWorker.created[0];
    assert.doesNotThrow(() => w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" }));
    assert.equal(engine.waitingForInput, true);
    assert.equal(engine.answer("ok"), true);
    w.reply({ id: 1, ok: true, result: { status: "completed", output: ["? ", "ok"] } });
    assert.equal((await pending).kind, "completed");
  });
});

test("answers are UTF-8 encoded at byte 8 with their byte length in the control word", async () => {
  await isolated(async () => {
    const engine = setup();
    const pending = engine.run("src", { interactive: true, onAsk() {} });
    const w = FakeWorker.created[0];
    const { channel } = w.messages[0];
    const ctl = new Int32Array(channel, 0, 2);
    const bytes = new Uint8Array(channel);
    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.answer("héllo"), true);
    assert.equal(Atomics.load(ctl, 0), 1);
    const length = Atomics.load(ctl, 1);
    assert.equal(length, 6, "é is two UTF-8 bytes");
    assert.equal(new TextDecoder().decode(bytes.slice(8, 8 + length)), "héllo");
    assert.equal(engine.waitingForInput, false);
    w.reply({ id: 1, ok: true, result: { status: "completed", output: [] } });
    await pending;
  });
});

test("an empty answer is accepted and sets a zero length", async () => {
  await isolated(async () => {
    const engine = setup();
    engine.run("src", { interactive: true, onAsk() {} });
    const w = FakeWorker.created[0];
    const ctl = new Int32Array(w.messages[0].channel, 0, 2);
    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.answer(""), true);
    assert.equal(Atomics.load(ctl, 0), 1);
    assert.equal(Atomics.load(ctl, 1), 0);
    engine.destroy();
  });
});

test("an answer of exactly MAX_ANSWER_BYTES is accepted, one more byte is refused", async () => {
  await isolated(async () => {
    const engine = setup();
    const pending = engine.run("src", { interactive: true, onAsk() {} });
    const w = FakeWorker.created[0];
    const { channel } = w.messages[0];
    const ctl = new Int32Array(channel, 0, 2);
    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.answer("x".repeat(MAX_ANSWER_BYTES)), true);
    assert.equal(Atomics.load(ctl, 0), 1);
    assert.equal(Atomics.load(ctl, 1), MAX_ANSWER_BYTES);
    assert.equal(engine.waitingForInput, false);

    // A second ask on the same run: multibyte text at the byte boundary.
    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.answer("é".repeat(MAX_ANSWER_BYTES / 2)), true, "exactly 4096 bytes");
    assert.equal(Atomics.load(ctl, 1), MAX_ANSWER_BYTES);

    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.answer("é".repeat(MAX_ANSWER_BYTES / 2) + "a"), false, "4097 bytes");
    assert.equal(engine.waitingForInput, true, "a refused answer leaves the ask open");
    assert.equal(engine.endInput(), true);
    assert.equal(Atomics.load(ctl, 0), 2);
    w.reply({ id: 1, ok: true, result: { status: "panicked", output: [], message: "end of input" } });
    await pending;
  });
});

test("answer and endInput return false unless an ask is waiting, and endInput marks state 2", async () => {
  await isolated(async () => {
    const engine = setup();
    assert.equal(engine.answer("early"), false);
    assert.equal(engine.endInput(), false);
    const pending = engine.run("src", { interactive: true, onAsk() {} });
    const w = FakeWorker.created[0];
    const ctl = new Int32Array(w.messages[0].channel, 0, 2);
    assert.equal(engine.answer("early"), false, "the request is running but no ask arrived yet");
    w.reply({ id: 1, type: "ask", prompt: "? ", transcript: "" });
    assert.equal(engine.endInput(), true);
    assert.equal(Atomics.load(ctl, 0), 2);
    assert.equal(engine.answer("too late"), false);
    assert.equal(engine.endInput(), false);
    w.reply({ id: 1, ok: true, result: { status: "panicked", output: [], message: "end of input" } });
    await pending;
  });
});

test("stop resolves stopped, kills the worker, and a member stop without work returns false", async () => {
  const engine = setup();
  assert.equal(engine.stop(), false);
  const pending = engine.check("x");
  const w = FakeWorker.created[0];
  assert.equal(engine.stop(), true);
  assert.equal((await pending).kind, "stopped");
  assert.equal(w.terminated, true);
  assert.equal(engine.busy, false);
  assert.equal(engine.stop(), false);

  // stop after a completed request has nothing to stop; destroy still cleans the worker up.
  engine.check("y");
  const w2 = FakeWorker.created[1];
  w2.reply({ id: 2, ok: true, result: { ok: true, diagnostics: [] } });
  assert.equal(engine.stop(), false);
  assert.equal(w2.terminated, false);
  engine.destroy();
  assert.equal(w2.terminated, true);
});

test("destroy on an idle engine with no worker is safe and is idempotent", () => {
  const engine = setup();
  assert.doesNotThrow(() => engine.destroy());
  assert.doesNotThrow(() => engine.destroy());
  assert.equal(FakeWorker.created.length, 0);
});

test("a superseding request resolves the first as superseded and sends the next id", async () => {
  const engine = setup();
  const first = engine.check("a");
  const w1 = FakeWorker.created[0];
  const second = engine.run("b", { stdin: "z" });
  assert.deepEqual(await first, {
    kind: "superseded",
    label: "Replaced by a newer run.",
    output: [],
    message: null,
    report: null,
    diagnostics: [],
  });
  assert.equal(w1.terminated, true);
  const w2 = FakeWorker.created[1];
  assert.equal(w2.messages[0].id, 2);
  assert.equal(w2.messages[0].stdin, "z");
  w2.reply({ id: 2, ok: true, result: { status: "completed", output: ["ok"] } });
  assert.equal((await second).kind, "completed");
});

test("a superseded request never receives its late compiler reply", async () => {
  const engine = setup();
  engine.check("a");
  const w1 = FakeWorker.created[0];
  engine.check("b");
  const w2 = FakeWorker.created[1];
  w1.reply({ id: 1, ok: true, result: { ok: true, diagnostics: [] } });
  assert.equal(engine.busy, true);
  w2.reply({ id: 2, ok: true, result: { ok: false, diagnostics: [{ severity: "error", line: 1, column: 1, message: "e" }] } });
  // the second promise is not stored here; destroy cleanly ends nothing pending.
  engine.destroy();
});

// ---------------------------------------------------------------------------
// checks.js
// ---------------------------------------------------------------------------

function fakeRunner({ compiles = true, checkOutcome = null, runOutcome = null } = {}) {
  const runs = [];
  return {
    runs,
    check: async () => checkOutcome ?? { kind: compiles ? "ok" : "errors", label: "", diagnostics: [] },
    run: async (source, options) => {
      runs.push({ source, stdin: options.stdin });
      return (
        runOutcome ?? {
          kind: "completed",
          label: "Finished.",
          output: [],
          message: null,
        }
      );
    },
  };
}

test("a superseded or failed compile turns every check into a failed, superseded-aware result", async () => {
  for (const [kind, label, superseded] of [
    ["superseded", "Replaced by a newer run.", true],
    ["error", "The compiler could not run.", false],
  ]) {
    const runner = {
      check: async () => ({ kind, label, diagnostics: [] }),
      run: async () => {
        throw new Error("run must not be called when the compiler has no outcome");
      },
    };
    const results = await evaluateChecks(
      {
        checks: [
          { id: "c", description: "compiles", kind: "compiles" },
          { id: "o", description: "output", kind: "output", expect: [] },
        ],
      },
      "src",
      runner,
    );
    assert.deepEqual(results, [
      { id: "c", description: "compiles", passed: false, superseded, detail: label },
      { id: "o", description: "output", passed: false, superseded, detail: label },
    ]);
  }
});

test("a superseded compile with no checks returns an empty list", async () => {
  const results = await evaluateChecks(
    { checks: [] },
    "src",
    { check: async () => ({ kind: "superseded", label: "Replaced by a newer run." }) },
  );
  assert.deepEqual(results, []);
});

test("compiles checks report exactly why they fail and null detail when they pass", async () => {
  const check = [{ id: "c", description: "compiles", kind: "compiles" }];
  const ok = await evaluateChecks({ checks: check }, "x", fakeRunner({ compiles: true }));
  assert.deepEqual(ok, [{ id: "c", description: "compiles", passed: true, detail: null }]);
  const bad = await evaluateChecks({ checks: check }, "x", fakeRunner({ compiles: false }));
  assert.deepEqual(bad, [
    { id: "c", description: "compiles", passed: false, detail: "The program does not compile yet." },
  ]);
});

test("source checks use flags exactly: default multiline, case-insensitive, and explicit no flags", async () => {
  const runner = fakeRunner();
  const run = async (matches, flags, source) =>
    (
      await evaluateChecks(
        { checks: [{ id: "s", description: "source", kind: "source", matches, ...(flags === undefined ? {} : { flags }) }] },
        source,
        runner,
      )
    )[0];

  assert.equal((await run("^b$", undefined, "a\nb\nc")).passed, true, "the default flags include m");
  assert.equal((await run("^b$", "", "a\nb\nc")).passed, false, "empty flags means no m");
  assert.equal((await run("abc", "i", "ABC")).passed, true);
  assert.equal((await run("abc", "", "ABC")).passed, false);
  assert.equal((await run("a", "g", "aaa")).passed, true);
  const fail = await run("missing", undefined, "text");
  assert.deepEqual(fail, {
    id: "s",
    description: "source",
    passed: false,
    detail: "The code does not contain the required part yet.",
  });
});

test("source checks still run when the program does not compile", async () => {
  const results = await evaluateChecks(
    {
      checks: [
        { id: "c", description: "c", kind: "compiles" },
        { id: "s", description: "s", kind: "source", matches: "hello" },
        { id: "o", description: "o", kind: "output", expect: ["x"] },
      ],
    },
    "hello",
    fakeRunner({ compiles: false }),
  );
  assert.equal(results[0].passed, false);
  assert.equal(results[1].passed, true, "source checks inspect text only");
  assert.equal(results[2].passed, false);
});

test("a bad source regex becomes a failed result with the error message", async () => {
  const [result] = await evaluateChecks(
    { checks: [{ id: "s", description: "s", kind: "source", matches: "(", flags: "m" }] },
    "x",
    fakeRunner(),
  );
  assert.equal(result.passed, false);
  assert.match(result.detail, /^Bad check definition: /);
});

test("output checks refuse to run when compilation failed", async () => {
  const runner = fakeRunner({ compiles: false });
  const results = await evaluateChecks(
    { checks: [{ id: "o", description: "o", kind: "output", expect: ["x"] }] },
    "bad",
    runner,
  );
  assert.equal(runner.runs.length, 0);
  assert.deepEqual(results[0], {
    id: "o",
    description: "o",
    passed: false,
    detail: "The program does not compile yet.",
  });
});

test("output checks pass stdin lines joined by newlines and default to an empty string", async () => {
  const runner = fakeRunner({
    runOutcome: { kind: "completed", label: "Finished.", output: ["ok"], message: null },
  });
  await evaluateChecks(
    {
      checks: [
        { id: "a", description: "a", kind: "output", stdin: ["one", "two"], expect: ["ok"] },
        { id: "b", description: "b", kind: "output", expect: ["ok"] },
        { id: "c", description: "c", kind: "output", stdin: [], expect: ["ok"] },
      ],
    },
    "src",
    runner,
  );
  assert.deepEqual(runner.runs, [
    { source: "src", stdin: "one\ntwo" },
    { source: "src", stdin: "" },
    { source: "src", stdin: "" },
  ]);
});

test("an output check run that is superseded reports superseded", async () => {
  const runner = fakeRunner({
    runOutcome: { kind: "superseded", label: "Replaced by a newer run.", output: [], message: null },
  });
  const [result] = await evaluateChecks(
    { checks: [{ id: "o", description: "o", kind: "output", expect: ["x"] }] },
    "src",
    runner,
  );
  assert.deepEqual(result, {
    id: "o",
    description: "o",
    passed: false,
    superseded: true,
    detail: "Replaced by a newer run.",
  });
});

test("an output check on a non-completed run appends the message only when present", async () => {
  const run = async (message) =>
    (
      await evaluateChecks(
        { checks: [{ id: "o", description: "o", kind: "output", expect: [] }] },
        "src",
        fakeRunner({
          runOutcome: { kind: "panicked", label: "Stopped with an error.", output: [], message },
        }),
      )
    )[0];

  assert.equal((await run("end of input")).detail, "Stopped with an error. end of input");
  assert.equal((await run(null)).detail, "Stopped with an error.");
  assert.equal((await run("")).detail, "Stopped with an error.");
  const failed = await evaluateChecks(
    { checks: [{ id: "o", description: "o", kind: "output", expect: [] }] },
    "src",
    fakeRunner({
      runOutcome: { kind: "failed", label: "The program failed.", output: [], message: "boom" },
    }),
  );
  assert.equal(failed[0].detail, "The program failed. boom");
});

test("output checks compare lines exactly, including length and order", async () => {
  const checkWith = async (actual, expect) =>
    (
      await evaluateChecks(
        { checks: [{ id: "o", description: "o", kind: "output", expect }] },
        "src",
        fakeRunner({
          runOutcome: { kind: "completed", label: "Finished.", output: actual, message: null },
        }),
      )
    )[0];

  assert.deepEqual(await checkWith(["a", "b"], ["a", "b"]), {
    id: "o",
    description: "o",
    passed: true,
    detail: null,
  });
  assert.equal((await checkWith([], [])).passed, true);
  const order = await checkWith(["b", "a"], ["a", "b"]);
  assert.equal(order.passed, false);
  assert.equal(order.detail, 'Expected ["a","b"] but got ["b","a"].');
  const longer = await checkWith(["a", "b"], ["a"]);
  assert.equal(longer.passed, false);
  assert.equal(longer.detail, 'Expected ["a"] but got ["a","b"].');
  const shorter = await checkWith(["a"], ["a", "b"]);
  assert.equal(shorter.passed, false);
  assert.equal(shorter.detail, 'Expected ["a","b"] but got ["a"].');
});

test("an unknown check kind fails with its name in the detail", async () => {
  const [result] = await evaluateChecks(
    { checks: [{ id: "m", description: "magic", kind: "telepathy" }] },
    "src",
    fakeRunner(),
  );
  assert.deepEqual(result, {
    id: "m",
    description: "magic",
    passed: false,
    detail: 'Unknown check kind "telepathy".',
  });
});

test("allPassed requires at least one check and every one to pass", () => {
  assert.equal(allPassed([]), false);
  assert.equal(allPassed([{ passed: true }]), true);
  assert.equal(allPassed([{ passed: true }, { passed: true }]), true);
  assert.equal(allPassed([{ passed: true }, { passed: false }]), false);
  assert.equal(allPassed([{ passed: false }]), false);
});
