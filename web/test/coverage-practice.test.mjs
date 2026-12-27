import { test } from "node:test";
import assert from "node:assert/strict";
import {
  FakeTimers,
  FakeWorker,
  MemoryStorage,
  flushAsync,
  installPageGlobals,
  installFakeEditor,
  makeFetch,
  makePage,
  registerPageStubs,
  storageWithProgress,
  workerReply,
} from "./pages-harness.mjs";

registerPageStubs();
installFakeEditor();

const timer = new FakeTimers();
const page = makePage();
const storage = storageWithProgress({
  drafts: { "practice.scratch": "say saved\n" },
});
const fetchState = makeFetch();
let workerHandler = workerReply.both(["Hello, world!"]);
const env = installPageGlobals({
  documentMock: page.doc,
  storage,
  timers: timer,
  fetchMock: fetchState.fetchMock,
  workerHandler: (message) => workerHandler(message),
});
await import("../src/practice.js");
await flushAsync(6);

test("the practice page renders the header, the run-only playground, and a progress note", () => {
  assert.equal(page.main.children.length, 3);
  const [header, playground, note] = page.main.children;

  assert.equal(header.className, "page-head");
  const crumb = header.querySelector(".crumb");
  assert.equal(crumb.querySelector("a").href, "/");
  assert.equal(crumb.querySelector("a").textContent, "Course outline");
  assert.equal(header.querySelector("h1").textContent, "Practice");
  assert.match(header.querySelector(".lead").textContent, /Write any Lagom program here/);

  assert.equal(playground.className, "playground");
  assert.equal(playground.getAttribute("aria-label"), "Practice program");
  assert.equal(playground.querySelector(".pg-run").hidden, false);
  assert.equal(playground.querySelector(".pg-check").hidden, true, "no Check button on the practice page");
  assert.equal(playground.querySelector(".pg-reset").hidden, false);
  assert.equal(playground.querySelector(".pg-editor").style.height, "21em");
  const editorHost = playground.querySelector(".pg-editor");
  assert.ok(editorHost);
  assert.equal(playground.querySelector(".pg-note").textContent, "Showing your saved edits. Reset to starter code to see the original.");

  assert.equal(note.className, "note");
  assert.match(note.textContent, /kept only in this browser/);
  assert.equal(note.querySelector("strong"), null);
});

test("the topic bar and sidebar mount with no active lesson or topic", () => {
  const tabs = page.topicBar.querySelectorAll(".topic-tab");
  assert.equal(tabs.length, 2);
  assert.ok(tabs.every((tab) => tab.getAttribute("aria-current") === null));
  const rows = page.sidebar.querySelectorAll(".side-lesson");
  assert.equal(rows.length, 3);
  assert.ok(page.sidebar.querySelectorAll(".side-link").every((link) => link.getAttribute("aria-current") === null));
  assert.ok(fetchState.requests.includes("/content/course.json"));
});

test("running the saved draft sends it through the shared engine and shows the output", async () => {
  const playground = page.main.children[1];
  workerHandler = () => null;
  const runButton = playground.querySelector(".pg-run");
  runButton.click();
  await flushAsync(6);

  assert.equal(FakeWorker.instances.length, 1);
  const worker = FakeWorker.instances[0];
  const request = worker.messages.find((message) => message.type === "run");
  assert.equal(request.source, "say saved\n");
  assert.equal(request.stdin, "");
  assert.equal("channel" in request, false, "typed input needs cross-origin isolation");
  assert.equal(
    playground.querySelector(".pg-status").textContent,
    "Running. Typed input is off here: start the page with scripts/serve-web.py.",
  );

  worker.reply({
    id: request.id,
    ok: true,
    result: { status: "completed", output: ["Hello, world!"], diagnostics: [] },
  });
  await flushAsync(6);
  assert.deepEqual(
    playground.querySelector(".pg-transcript").children.map((child) => child.textContent),
    ["Hello, world!"],
  );
  assert.equal(playground.querySelector(".pg-status").textContent, "Finished.");
  assert.equal(playground.querySelector(".pg-result").hidden, false);
  assert.equal(playground.querySelector(".pg-result").dataset.kind, "completed");
});

test("a course load failure shows the sidebar error", async () => {
  const failPage = makePage();
  const failFetch = makeFetch({ failCourse: true });
  installPageGlobals({
    documentMock: failPage.doc,
    fetchMock: failFetch.fetchMock,
    timers: new FakeTimers(),
    storage: new MemoryStorage(),
    workerHandler,
  });
  await import("../src/practice.js?fail");
  await flushAsync(6);

  assert.equal(failPage.main.children.length, 3);
  assert.equal(failPage.topicBar.children.length, 0);
  assert.equal(failPage.sidebar.children.length, 1);
  const alert = failPage.sidebar.children[0];
  assert.equal(alert.className, "error");
  assert.equal(alert.getAttribute("role"), "alert");
  assert.equal(alert.textContent, "Lessons could not load. Could not load /content/course.json (500).");
  assert.ok(env.storage);
  assert.equal(typeof timer.run, "function");
});
