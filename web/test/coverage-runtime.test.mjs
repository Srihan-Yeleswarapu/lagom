import { test } from "node:test";
import assert from "node:assert/strict";
import { PROGRESS_KEY } from "../src/progress.js";

// runtime.js builds a page-wide engine and progress store at import time.
// Each test imports a fresh copy with a cache-busting query so the browser
// globals (window, Worker) it reads can be controlled for that copy only.

class MemoryStorage {
  constructor() {
    this.map = new Map();
    this.probes = [];
    this.writes = [];
  }
  getItem(key) {
    if (key === "lagom.probe") this.probes.push(key);
    return this.map.has(key) ? this.map.get(key) : null;
  }
  setItem(key, value) {
    this.writes.push([key, String(value)]);
    this.map.set(key, String(value));
  }
  removeItem(key) {
    this.map.delete(key);
  }
}

class FakeWorker {
  static instances = [];
  constructor(url, options) {
    this.url = url;
    this.options = options;
    this.messages = [];
    this.terminated = false;
    FakeWorker.instances.push(this);
  }
  postMessage(message) {
    this.messages.push(message);
  }
  terminate() {
    this.terminated = true;
  }
  reply(data) {
    this.onmessage({ data });
  }
}

async function withGlobal(name, value, fn) {
  const had = Object.prototype.hasOwnProperty.call(globalThis, name);
  const previous = globalThis[name];
  globalThis[name] = value;
  try {
    return await fn();
  } finally {
    if (had) globalThis[name] = previous;
    else delete globalThis[name];
  }
}

test("runtime with no browser window uses an in-memory progress fallback", async () => {
  const runtime = await import("../src/runtime.js?no-window");
  assert.deepEqual(Object.keys(runtime).sort(), ["engine", "progress", "runner"]);
  assert.equal(runtime.progress.persistent, true);
  runtime.progress.markVisited("basics.print");
  assert.equal(runtime.progress.get("basics.print").visited, true);
  runtime.progress.saveDraft("p", "say 1");
  assert.equal(runtime.progress.getDraft("p"), "say 1");
  assert.equal(typeof runtime.engine.check, "function");
  assert.equal(typeof runtime.runner.check, "function");
  assert.equal(typeof runtime.runner.run, "function");
});

test("runtime reads window.localStorage when it is available", async () => {
  const storage = new MemoryStorage();
  await withGlobal("window", { localStorage: storage }, async () => {
    const runtime = await import("../src/runtime.js?with-storage");
    assert.deepEqual(storage.probes, ["lagom.probe"], "it probes storage once at setup");
    runtime.progress.markVisited("basics.print");
    const stored = storage.map.get(PROGRESS_KEY);
    assert.ok(stored, "progress is written to the browser's storage");
    assert.equal(JSON.parse(stored).lessons["basics.print"].visited, true);
    const fresh = await import("../src/runtime.js?with-storage-2");
    // A new page import on the same storage sees the saved progress.
    assert.equal(fresh.progress.get("basics.print").visited, true);
  });
});

test("runtime falls back to memory when reading window.localStorage throws", async () => {
  const broken = {
    get localStorage() {
      throw new Error("blocked by privacy mode");
    },
  };
  await withGlobal("window", broken, async () => {
    const runtime = await import("../src/runtime.js?blocked-storage");
    assert.equal(runtime.progress.persistent, true, "the memory fallback writes work");
    runtime.progress.markVisited("a");
    runtime.progress.markAttempted("a");
    assert.deepEqual(runtime.progress.get("a"), {
      visited: true,
      attempted: true,
      completed: false,
    });
  });
});

test("the fallback storage implements removeItem and does not share between imports", async () => {
  const first = await import("../src/runtime.js?fallback-one");
  first.progress.saveDraft("shared", "one");
  first.progress.removeDraft("shared");
  assert.equal(first.progress.getDraft("shared"), null);
  const second = await import("../src/runtime.js?fallback-two");
  assert.equal(second.progress.getDraft("shared"), null);
  second.progress.markCompleted("x");
  assert.equal(first.progress.get("x").completed, false);
});

test("runner.check and runner.run talk to the page-wide engine worker", async () => {
  FakeWorker.instances.length = 0;
  await withGlobal("Worker", FakeWorker, async () => {
    const runtime = await import("../src/runtime.js?with-worker");
    const checkPromise = runtime.runner.check("say 1");
    assert.equal(runtime.engine.busy, true, "the exported engine is the runner's engine");
    assert.equal(FakeWorker.instances.length, 1);
    const worker = FakeWorker.instances[0];
    assert.ok(worker.url instanceof URL);
    assert.match(worker.url.pathname, /\/runner\.worker\.js$/);
    assert.deepEqual(worker.options, { type: "module" });
    assert.equal(worker.messages[0].type, "check");
    assert.equal(worker.messages[0].source, "say 1");
    worker.reply({ id: worker.messages[0].id, ok: true, result: { ok: true, diagnostics: [] } });
    assert.equal((await checkPromise).kind, "ok");

    const runPromise = runtime.runner.run("say 2", { stdin: "a\nb" });
    assert.equal(worker.messages.length, 2, "the same worker handles the next request");
    assert.equal(worker.messages[1].type, "run");
    assert.equal(worker.messages[1].stdin, "a\nb");
    worker.reply({
      id: worker.messages[1].id,
      ok: true,
      result: { status: "completed", output: ["say 2"] },
    });
    const outcome = await runPromise;
    assert.equal(outcome.kind, "completed");
    assert.deepEqual(outcome.output, ["say 2"]);
    runtime.engine.destroy();
    assert.equal(worker.terminated, true);
  });
});

test("runner.run without options sends an empty stdin string", async () => {
  FakeWorker.instances.length = 0;
  await withGlobal("Worker", FakeWorker, async () => {
    const runtime = await import("../src/runtime.js?with-worker-default-stdin");
    const pending = runtime.runner.run("say 2");
    const worker = FakeWorker.instances[0];
    assert.equal(worker.messages[0].stdin, "");
    assert.equal("channel" in worker.messages[0], false);
    worker.reply({
      id: worker.messages[0].id,
      ok: true,
      result: { status: "completed", output: [] },
    });
    await pending;
    runtime.engine.destroy();
  });
});
