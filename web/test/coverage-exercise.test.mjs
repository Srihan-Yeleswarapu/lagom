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
const { createExercise } = await import("../src/exercise.js");

function makeRunner() {
  const runner = {
    checkCalls: [],
    runCalls: [],
    pendingCheck: [],
    pendingRun: [],
    check(source) {
      runner.checkCalls.push(source);
      return new Promise((resolve) => runner.pendingCheck.push(resolve));
    },
    run(source, options) {
      runner.runCalls.push({ source, stdin: options.stdin });
      return new Promise((resolve) => runner.pendingRun.push(resolve));
    },
    async finishCheck(outcome) {
      runner.pendingCheck.shift()(outcome);
      await flushAsync();
    },
    async finishRun(outcome) {
      runner.pendingRun.shift()(outcome);
      await flushAsync();
    },
  };
  return runner;
}

function setup(exercise = {}, { completed = false, busy = false } = {}) {
  const page = makePage();
  const storage = new MemoryStorage();
  const store = createProgressStore(storage);
  const counts = { attempted: 0, completed: 0 };
  const progress = {
    ...store,
    markAttempted(id) {
      counts.attempted += 1;
      return store.markAttempted(id);
    },
    markCompleted(id) {
      counts.completed += 1;
      return store.markCompleted(id);
    },
  };
  if (completed) store.markCompleted(exercise.id ?? "ex1");
  installPageGlobals({ documentMock: page.doc, storage });
  const factory = installFakeEditor();
  const runner = makeRunner();
  const engine = { busy };
  const attempts = [];
  const changes = [];
  const full = {
    id: "ex1",
    title: "Greet",
    prompt: "Write a greeting",
    starter: 'say "hi"\n',
    checks: [
      { id: "c1", description: "It compiles", kind: "compiles" },
      { id: "c2", description: "It says hi", kind: "output", expect: ["hi"] },
    ],
    ...exercise,
  };
  const widget = createExercise(full, {
    runner,
    engine,
    progress,
    onAttempt: () => attempts.push(1),
    onChange: () => changes.push(1),
  });
  return {
    page,
    storage,
    store,
    progress,
    counts,
    factory,
    runner,
    engine,
    attempts,
    changes,
    widget,
    exercise: full,
    editor: factory.created[0],
    root: widget.element,
    button: widget.element.querySelector(".ex-check"),
    summary: widget.element.querySelector(".ex-summary"),
    badge: widget.element.querySelector(".ex-badge"),
    list: widget.element.querySelector(".ex-checks"),
    playground: widget.element.querySelector(".playground"),
  };
}

function checkItems(list) {
  return list.children.map((item) => ({
    className: item.className,
    checkId: item.dataset.checkId,
    text: item.textContent,
    mark: item.querySelector(".ex-mark")?.textContent,
    srOnly: item.querySelector(".sr-only")?.textContent,
    detail: item.querySelector(".ex-detail")?.textContent ?? null,
  }));
}

test("an exercise renders its title, prompt, playground, initial checks, and returned handle", () => {
  const p = setup();
  assert.equal(p.root.tagName, "section");
  assert.equal(p.root.className, "exercise");
  assert.equal(p.root.getAttribute("aria-labelledby"), "ex-ex1-title");
  const heading = p.root.querySelector("h2");
  assert.equal(heading.getAttribute("id"), "ex-ex1-title");
  assert.match(heading.textContent, /^Greet/);
  assert.equal(p.badge.textContent, "Completed");
  assert.equal(p.badge.hidden, true);
  assert.equal(p.root.querySelector(".ex-prompt").textContent, "Write a greeting");
  assert.equal(p.button.textContent, "Check my answer");
  assert.equal(p.summary.tagName, "p");
  assert.equal(p.summary.getAttribute("role"), "status");
  assert.equal(p.summary.textContent, "Press Check my answer to test your code.");
  assert.equal(p.root.querySelector(".ex-actions").children.length, 2);

  const items = checkItems(p.list);
  assert.equal(items.length, 2);
  assert.deepEqual(
    items.map((item) => [item.className, item.checkId, item.mark, item.srOnly]),
    [
      ["ex-pending", "c1", "•", "Not checked yet: "],
      ["ex-pending", "c2", "•", "Not checked yet: "],
    ],
  );
  assert.equal(items[0].text, "•Not checked yet: It compiles");
  assert.equal(items[1].text, "•Not checked yet: It says hi");
  assert.equal(p.list.getAttribute("aria-label"), "Checks");

  assert.equal(p.playground.className, "playground");
  assert.equal(p.editor.options.parent, p.playground.querySelector(".pg-editor"));
  assert.equal(p.editor.options.doc, 'say "hi"\n');
  assert.equal(p.editor.options.editable, true);
  assert.equal(p.editor.options.label, "Code for: Write a greeting");
  assert.equal(p.playground.querySelector(".pg-editor").style.height, "9em");

  p.widget.focus();
  assert.equal(p.editor.focusCount, 1);
});

test("runMode and inputMode default to both and none, and explicit values pass through", async () => {
  const defaults = setup();
  assert.equal(defaults.playground.querySelector(".pg-run").hidden, false);
  assert.equal(defaults.playground.querySelector(".pg-check").hidden, false);
  let seen = null;
  defaults.engine.run = (source, options) => {
    seen = options;
    return new Promise(() => {});
  };
  defaults.playground.querySelector(".pg-run").click();
  await flushAsync();
  assert.equal(seen.interactive, false, "the default inputMode is none");

  const explicit = setup({ runMode: "run", inputMode: "ask" });
  assert.equal(explicit.playground.querySelector(".pg-run").hidden, false);
  assert.equal(explicit.playground.querySelector(".pg-check").hidden, true);
  explicit.engine.run = (source, options) => {
    seen = options;
    return new Promise(() => {});
  };
  explicit.playground.querySelector(".pg-run").click();
  await flushAsync();
  assert.equal(seen.interactive, true, "inputMode ask reaches the engine");
  assert.equal(
    explicit.playground.querySelector(".pg-status").textContent,
    "Running. Typed input is off here: start the page with scripts/serve-web.py.",
  );
});

test("a missing title uses the default heading", () => {
  const p = setup({ title: undefined });
  const heading = p.root.querySelector("h2");
  assert.match(heading.textContent, /^Exercise/);
});

test("an already completed exercise starts with the badge and a passing check does not complete it again", async () => {
  const p = setup({}, { completed: true });
  assert.equal(p.badge.hidden, false);
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
  await p.runner.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["hi"],
    message: null,
  });
  assert.equal(p.summary.textContent, "All checks pass. Exercise complete.");
  assert.equal(p.badge.hidden, false);
  assert.equal(p.counts.completed, 0, "completion is recorded once");
  assert.deepEqual(p.changes, [], "no change notification when the exercise was already complete");
});

test("checking while the engine is busy asks the learner to wait", async () => {
  const p = setup({}, { busy: true });
  p.button.click();
  await flushAsync();
  assert.equal(p.summary.textContent, "Wait for the current run to finish, then check again.");
  assert.equal(p.button.disabled, false);
  assert.equal(p.runner.checkCalls.length, 0);
  assert.equal(p.counts.attempted, 0);
  assert.deepEqual(p.attempts, []);
});

test("a fully passing check marks the exercise complete and shows each passed result", async () => {
  const p = setup();
  p.button.click();
  await flushAsync();
  assert.equal(p.button.disabled, true);
  assert.equal(p.button.textContent, "Checking…");
  assert.equal(p.summary.textContent, "Checking…");
  assert.equal(p.counts.attempted, 1);
  assert.equal(p.checkItems, undefined);
  assert.equal(p.store.get("ex1").attempted, true);
  assert.deepEqual(p.attempts, [1]);
  assert.deepEqual(p.runner.checkCalls, ['say "hi"\n']);

  await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
  assert.deepEqual(p.runner.runCalls, [{ source: 'say "hi"\n', stdin: "" }]);

  await p.runner.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["hi"],
    message: null,
  });
  assert.equal(p.summary.textContent, "All checks pass. Exercise complete.");
  assert.equal(p.button.disabled, false);
  assert.equal(p.button.textContent, "Check my answer");
  assert.equal(p.store.get("ex1").completed, true);
  assert.equal(p.badge.hidden, false);
  assert.equal(p.counts.completed, 1);
  assert.deepEqual(p.changes, [1]);
  const items = checkItems(p.list);
  assert.deepEqual(
    items.map((item) => [item.className, item.checkId, item.mark, item.srOnly, item.detail]),
    [
      ["ex-pass", "c1", "✓", "Passed: ", null],
      ["ex-pass", "c2", "✓", "Passed: ", null],
    ],
  );
});

test("checking again after completion still reports pass but does not re-record completion", async () => {
  const p = setup();
  const run = async () => {
    p.button.click();
    await flushAsync();
    await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
    await p.runner.finishRun({
      kind: "completed",
      label: "Finished.",
      output: ["hi"],
      message: null,
    });
  };
  await run();
  assert.equal(p.counts.completed, 1);
  assert.deepEqual(p.changes, [1]);

  await run();
  assert.equal(p.summary.textContent, "All checks pass. Exercise complete.");
  assert.equal(p.counts.completed, 1);
  assert.deepEqual(p.changes, [1]);
  assert.equal(p.badge.hidden, false);
});

test("a failing check shows pass and fail results, the counts, and the failure detail", async () => {
  const p = setup({
    checks: [
      { id: "c1", description: "It compiles", kind: "compiles" },
      {
        id: "c2",
        description: "It prints hello",
        kind: "source",
        matches: "hello",
      },
      { id: "c3", description: "It runs", kind: "output", expect: ["hi"] },
    ],
  });
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
  await p.runner.finishRun({
    kind: "completed",
    label: "Finished.",
    output: ["hi"],
    message: null,
  });
  assert.equal(p.summary.textContent, "2 of 3 checks pass.");
  assert.equal(p.store.get("ex1").completed, false);
  assert.equal(p.counts.completed, 0);
  assert.deepEqual(p.changes, []);
  assert.equal(p.badge.hidden, true);
  const items = checkItems(p.list);
  assert.deepEqual(
    items.map((item) => [item.className, item.mark, item.srOnly, item.detail]),
    [
      ["ex-pass", "✓", "Passed: ", null],
      ["ex-fail", "✗", "Not passed: ", " The code does not contain the required part yet."],
      ["ex-pass", "✓", "Passed: ", null],
    ],
  );
  assert.equal(items[1].text, "✗Not passed: It prints hello The code does not contain the required part yet.");
});

test("the count sentence uses check for one check and checks for several", async () => {
  const single = setup({
    checks: [{ id: "c1", description: "Comps", kind: "compiles" }],
  });
  single.button.click();
  await flushAsync();
  await single.runner.finishCheck({ kind: "errors", diagnostics: [] });
  assert.equal(single.summary.textContent, "0 of 1 check pass.");
  assert.equal(single.counts.completed, 0);

  const several = setup({
    checks: [
      { id: "c1", description: "Comps", kind: "compiles" },
      { id: "c2", description: "Source", kind: "source", matches: "nope" },
    ],
  });
  several.button.click();
  await flushAsync();
  await several.runner.finishCheck({ kind: "ok", diagnostics: [] });
  assert.equal(several.summary.textContent, "1 of 2 checks pass.");
});

test("a superseded check reports replacement and does not render results or complete the exercise", async () => {
  const p = setup();
  p.button.click();
  await flushAsync();
  assert.equal(p.summary.textContent, "Checking…");
  await p.runner.finishCheck({
    kind: "superseded",
    label: "Replaced by a newer run.",
    diagnostics: [],
  });
  assert.equal(p.summary.textContent, "Your check was replaced by a newer run. Check again.");
  assert.equal(p.button.disabled, false);
  assert.equal(p.checkItems, undefined);
  assert.deepEqual(
    checkItems(p.list).map((item) => item.className),
    ["ex-pending", "ex-pending"],
  );
  assert.equal(p.counts.completed, 0);
  assert.equal(p.store.get("ex1").completed, false);
  assert.deepEqual(p.changes, []);
  assert.equal(p.badge.hidden, true);
});

test("a superseded output run reports replacement without rendering results", async () => {
  const p = setup();
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
  await p.runner.finishRun({
    kind: "superseded",
    label: "Replaced by a newer run.",
    output: [],
    message: null,
  });
  assert.equal(p.summary.textContent, "Your check was replaced by a newer run. Check again.");
  assert.equal(p.counts.completed, 0);
  assert.deepEqual(p.changes, []);
  assert.deepEqual(
    checkItems(p.list).map((item) => item.className),
    ["ex-pending", "ex-pending"],
  );
});

test("a check that does not compile fails the output check with its detail", async () => {
  const p = setup();
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "errors", diagnostics: [] });
  assert.equal(p.runner.runCalls.length, 0, "output checks do not run when compilation fails");
  assert.equal(p.summary.textContent, "0 of 2 checks pass.");
  const items = checkItems(p.list);
  assert.equal(items[0].className, "ex-fail");
  assert.equal(items[0].detail, " The program does not compile yet.");
  assert.equal(items[1].className, "ex-fail");
  assert.equal(items[1].detail, " The program does not compile yet.");
});

test("the check button restarts after a check completes even when every check fails", async () => {
  const p = setup({ checks: [{ id: "c1", description: "Comps", kind: "compiles" }] });
  p.button.click();
  await flushAsync();
  assert.equal(p.button.textContent, "Checking…");
  await p.runner.finishCheck({ kind: "errors", diagnostics: [] });
  assert.equal(p.button.textContent, "Check my answer");
  assert.equal(p.button.disabled, false);
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "errors", diagnostics: [] });
  assert.equal(p.runner.checkCalls.length, 2);
  assert.equal(p.counts.attempted, 2);
  assert.equal(p.summary.textContent, "0 of 1 check pass.");
});

test("an exercise without checks never completes", async () => {
  const p = setup({ checks: [] });
  p.button.click();
  await flushAsync();
  await p.runner.finishCheck({ kind: "ok", diagnostics: [] });
  assert.equal(p.summary.textContent, "0 of 0 checks pass.");
  assert.equal(p.counts.completed, 0);
  assert.equal(p.store.get("ex1").completed, false);
  assert.deepEqual(p.changes, []);
});
