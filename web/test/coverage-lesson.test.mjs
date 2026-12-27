import { test } from "node:test";
import assert from "node:assert/strict";
import {
  FakeTimers,
  FakeWorker,
  MemoryStorage,
  flushAsync,
  installFakeEditor,
  installPageGlobals,
  makeFetch,
  makePage,
  registerPageStubs,
  workerReply,
} from "./pages-harness.mjs";
import { DRAFTS_KEY, PROGRESS_KEY } from "../src/progress.js";

registerPageStubs();
const editorFactory = installFakeEditor();

const course = {
  title: "Tiny Course",
  topics: [
    {
      id: "basics",
      title: "Basics",
      lessons: ["basics.first", "basics.second", "basics.third"],
    },
  ],
};

const readingLesson = {
  id: "basics.first",
  title: "First Lesson",
  objective: "Read the first idea",
  minutes: 2,
  body: [{ type: "p", text: "Just read." }],
};

const longCode = Array.from({ length: 15 }, (_, i) => `say ${i + 1}`).join("\n") + "\n";

const secondLesson = {
  id: "basics.second",
  title: "Second Lesson",
  objective: "Learn the second idea",
  minutes: 7,
  body: [
    { type: "p", text: "A paragraph." },
    { type: "list", items: ["One", "Two"] },
    { type: "note", text: "A note." },
    { type: "code", title: "C header", language: "c", code: "int x;" },
    { type: "code", code: 'say "hello"\n' },
    { type: "code", language: "sh", code: "lagom run" },
    { type: "code", language: "text", code: "plain words" },
    { type: "example", title: "Hello", code: "say \"hi\"", expected: ["hi"] },
    {
      type: "example",
      title: "Long",
      code: longCode,
      expected: ["1"],
      inputMode: "ask",
    },
    {
      type: "example",
      title: "Ask",
      code: 'say "one"\n',
      inputMode: "ask",
      expected: ["one"],
    },
    {
      type: "exercise",
      id: "basics.second.ex1",
      title: "Say hi",
      prompt: "Print hi",
      starter: 'say "hi"\n',
      checks: [{ id: "c1", description: "It compiles", kind: "compiles" }],
    },
    { type: "unknown", text: "ignored" },
  ],
};

const thirdLesson = {
  id: "basics.third",
  title: "Third Lesson",
  objective: "Keep going",
  minutes: 3,
  body: [{ type: "p", text: "End." }],
};

const lessons = {
  "basics.first": readingLesson,
  "basics.second": secondLesson,
  "basics.third": thirdLesson,
};

const replyAll = workerReply.both(["hi"]);

const page = makePage();
const storage = new MemoryStorage();
const timers = new FakeTimers();
const fetchState = makeFetch({ course, lessons });
const clipboardWrites = [];
const env = installPageGlobals({
  documentMock: page.doc,
  storage,
  timers,
  fetchMock: fetchState.fetchMock,
  pathname: "/lesson/basics.second",
  confirm: () => true,
  clipboard: { writeText: async (text) => clipboardWrites.push(text) },
  workerHandler: (message) => replyAll(message),
});
await import("../src/lesson.js");
await flushAsync(10);

const main = page.main;
const statusLine = () => main.querySelector('[role="status"]');
const footer = () => main.querySelector(".lesson-foot");
const pagers = () => main.querySelectorAll(".pager");
const examples = () => main.querySelectorAll(".example");
const sidebarRows = () => page.sidebar.querySelectorAll(".side-lesson");
const activeSideRow = () =>
  sidebarRows().find((row) => row.querySelector(".side-link").getAttribute("aria-current") === "page");
const storedProgress = () => JSON.parse(storage.getItem(PROGRESS_KEY));
const storedDrafts = () => JSON.parse(storage.getItem(DRAFTS_KEY));

test("the lesson page renders the header, pagers, every block, examples, exercise, and footer", () => {
  assert.equal(page.doc.title, "Second Lesson · Learn Lagom");
  assert.equal(storedProgress().lessons["basics.second"].visited, true);
  assert.equal(main.children.length, 6);
  const [crumbs, header, topPager, body, foot, bottomPager] = main.children;

  assert.equal(crumbs.className, "crumbs");
  const crumbLinks = crumbs.querySelectorAll("a");
  assert.deepEqual(
    crumbLinks.map((link) => [link.getAttribute("href"), link.textContent]),
    [
      ["/", "Course"],
      ["/#basics", "Basics"],
    ],
  );
  assert.equal(crumbs.textContent, "Course › Basics › Second Lesson");

  assert.equal(header.className, "lesson-head");
  assert.equal(header.querySelector("h1").textContent, "Second Lesson");
  assert.equal(header.querySelector(".objective").textContent, "Learn the second idea");
  const headerMetas = header.querySelectorAll("p");
  assert.equal(headerMetas[1].textContent, "About 7 minutes");
  assert.equal(headerMetas[2].getAttribute("role"), "status");
  assert.equal(headerMetas[2].textContent, "Status: Visited");

  for (const pager of [topPager, bottomPager]) {
    assert.equal(pager.className, "pager");
    assert.equal(pager.getAttribute("aria-label"), "Lesson navigation");
    assert.equal(pager.children.length, 2);
    const prev = pager.children[0];
    const next = pager.children[1];
    assert.equal(prev.className, "pager-link prev");
    assert.equal(prev.href, "/lesson/basics.first");
    assert.equal(prev.children[0].textContent, "‹ Previous");
    assert.equal(prev.children[1].textContent, "First Lesson");
    assert.equal(next.className, "pager-link next");
    assert.equal(next.href, "/lesson/basics.third");
    assert.equal(next.children[0].textContent, "Next ›");
    assert.equal(next.children[1].textContent, "Third Lesson");
  }

  assert.equal(body.className, "lesson-body");
  assert.equal(body.children.length, 11, "the unknown block renders nothing");
  assert.equal(body.children[0].textContent, "A paragraph.");
  assert.equal(body.children[1].className, "lesson-list");
  assert.deepEqual(
    body.children[1].children.map((li) => li.textContent),
    ["One", "Two"],
  );
  const callout = body.children[2];
  assert.equal(callout.className, "callout");
  assert.equal(callout.children[0].textContent, "Note");
  assert.equal(callout.children[1].textContent, "A note.");

  const snippets = body.children.slice(3, 7);
  assert.deepEqual(
    snippets.map((snippet) => snippet.querySelector(".snippet-title").textContent),
    ["C header", "Lagom", "Terminal", "Text"],
  );
  assert.deepEqual(
    snippets.map((snippet) => snippet.querySelector(".snippet-code").textContent),
    ["int x;", 'say "hello"\n', "lagom run", "plain words"],
  );
  for (const snippet of snippets) {
    assert.equal(snippet.className, "snippet");
    assert.equal(snippet.querySelector("figcaption").className, "snippet-head");
    assert.equal(snippet.querySelector(".snippet-copy").textContent, "Copy");
  }

  const exampleNodes = examples();
  assert.equal(exampleNodes.length, 3);
  assert.deepEqual(
    exampleNodes.map((node) => node.querySelector("h2").textContent),
    ["Hello", "Long", "Ask"],
  );
  assert.deepEqual(
    exampleNodes.map((node) => node.querySelector(".expected").textContent),
    ["hi", "1", "one"],
  );
  for (const example of exampleNodes) {
    assert.equal(example.className, "example");
    assert.equal(example.querySelector(".expected-label").textContent, "Expected output");
    const playground = example.querySelector(".playground");
    assert.equal(playground.querySelector(".pg-run").hidden, false);
    assert.equal(playground.querySelector(".pg-check").hidden, true, "examples are run-only");
    assert.equal(playground.querySelector(".pg-label"), null);
  }
  assert.deepEqual(
    exampleNodes.map((node) => node.querySelector(".pg-editor").style.height),
    ["4.5em", "21em", "4.5em"],
  );
  assert.equal(editorFactory.created.length, 4);
  assert.equal(editorFactory.created[0].options.doc, 'say "hi"');
  assert.equal(editorFactory.created[0].options.label, "Example: Hello");
  assert.equal(editorFactory.created[0].options.editable, true);
  assert.equal(editorFactory.created[1].options.doc, longCode);
  assert.equal(editorFactory.created[1].options.label, "Example: Long");
  assert.equal(editorFactory.created[2].options.doc, 'say "one"\n');
  assert.equal(editorFactory.created[2].options.label, "Example: Ask");

  const exercise = body.children[10];
  assert.equal(exercise.className, "exercise");
  assert.equal(exercise.querySelector("h2").getAttribute("id"), "ex-basics.second.ex1-title");
  assert.match(exercise.querySelector("h2").textContent, /^Say hi/);
  assert.equal(exercise.querySelector(".ex-prompt").textContent, "Print hi");
  assert.equal(exercise.querySelector(".ex-check").textContent, "Check my answer");
  assert.equal(exercise.querySelector(".ex-checks").children[0].dataset.checkId, "c1");
  assert.equal(exercise.querySelector(".ex-badge").hidden, true);
  assert.equal(editorFactory.created[3].options.doc, 'say "hi"\n');
  assert.equal(editorFactory.created[3].options.label, "Code for: Print hi");

  assert.equal(foot.className, "lesson-foot");
  const notes = foot.querySelectorAll("p.note");
  assert.equal(notes.length, 2);
  assert.equal(notes[0].textContent, "Finish every exercise on this page to complete the lesson.");
  assert.match(notes[1].textContent, /kept only in this browser/);
  assert.equal(foot.querySelector(".mark-complete"), null);
  assert.equal(foot.querySelector(".reset-lesson").textContent, "Clear progress for this lesson");

  assert.equal(sidebarRows().length, 3);
  assert.equal(activeSideRow().className, "side-lesson lesson-visited");
  const activeTab = page.topicBar.querySelector(".topic-tab");
  assert.equal(activeTab.getAttribute("aria-current"), "page");
  assert.equal(activeTab.textContent, "Basics");
  assert.ok(fetchState.requests.includes("/content/lessons/basics.first.json"));
  assert.ok(fetchState.requests.includes("/content/lessons/basics.third.json"));
  assert.ok(pagers().length === 2);
});

test("Copy writes the snippet, says Copied, and resets after 1.6 seconds; a failure says Select and copy", async () => {
  timers.timers.clear();
  const snippets = main.querySelector(".lesson-body").querySelectorAll(".snippet");
  const first = snippets[0].querySelector(".snippet-copy");
  first.click();
  await flushAsync(4);
  assert.deepEqual(clipboardWrites, ["int x;"]);
  assert.equal(first.textContent, "Copied");
  timers.run(1599);
  assert.equal(first.textContent, "Copied");
  timers.run(1);
  assert.equal(first.textContent, "Copy");

  timers.timers.clear();
  env.navigator.clipboard.writeText = async () => {
    throw new Error("permission denied");
  };
  const third = snippets[2].querySelector(".snippet-copy");
  third.click();
  await flushAsync(4);
  assert.equal(third.textContent, "Select and copy");
  timers.run(1599);
  assert.equal(third.textContent, "Select and copy");
  timers.run(1);
  assert.equal(third.textContent, "Copy");
  assert.deepEqual(clipboardWrites, ["int x;"]);
});

test("running an example marks the lesson attempted, sends the code, and shows its output", async () => {
  timers.timers.clear();
  FakeWorker.handler = replyAll;
  const hello = examples()[0];
  hello.querySelector(".pg-run").click();
  await flushAsync(8);

  const worker = FakeWorker.instances.at(-1);
  const request = worker.messages.find((message) => message.type === "run");
  assert.equal(request.source, 'say "hi"');
  assert.equal(request.stdin, "");
  assert.equal("channel" in request, false);
  assert.equal(hello.querySelector(".pg-status").textContent, "Finished.");
  assert.deepEqual(
    hello.querySelector(".pg-transcript").children.map((child) => child.textContent),
    ["hi"],
  );
  assert.equal(hello.querySelector(".pg-result").dataset.kind, "completed");

  assert.equal(statusLine().textContent, "Status: Attempted");
  assert.equal(activeSideRow().className, "side-lesson lesson-attempted");
  assert.equal(storedProgress().lessons["basics.second"].attempted, true);
});

test("an example with ask explains that typed input is off, and its answer is not sent a channel", async () => {
  const ask = examples()[2];
  FakeWorker.handler = () => null;
  ask.querySelector(".pg-run").click();
  await flushAsync(4);
  assert.equal(
    ask.querySelector(".pg-status").textContent,
    "Running. Typed input is off here: start the page with scripts/serve-web.py.",
  );
  const worker = FakeWorker.instances.at(-1);
  const request = worker.messages.at(-1);
  assert.equal(request.type, "run");
  assert.equal(request.source, 'say "one"\n');
  assert.equal("channel" in request, false);

  worker.reply({
    id: request.id,
    ok: true,
    result: { status: "completed", output: ["one"], diagnostics: [] },
  });
  FakeWorker.handler = replyAll;
  await flushAsync(8);
  assert.equal(ask.querySelector(".pg-status").textContent, "Finished.");
  assert.deepEqual(
    ask.querySelector(".pg-transcript").children.map((child) => child.textContent),
    ["one"],
  );
});

test("passing every exercise check completes the lesson and refreshes the status and sidebar", async () => {
  FakeWorker.handler = replyAll;
  const exercise = main.querySelector(".exercise");
  exercise.querySelector(".ex-check").click();
  await flushAsync(12);

  assert.equal(exercise.querySelector(".ex-summary").textContent, "All checks pass. Exercise complete.");
  assert.equal(exercise.querySelector(".ex-badge").hidden, false);
  assert.equal(statusLine().textContent, "Status: Completed");
  assert.equal(activeSideRow().className, "side-lesson lesson-completed");
  const progress = storedProgress().lessons;
  assert.equal(progress["basics.second.ex1"].completed, true);
  assert.equal(progress["basics.second"].visited, true);
  assert.equal(footer().querySelector(".mark-complete"), null);
});

test("Clear progress asks first, then clears lesson flags, exercise completion, and its drafts only", () => {
  timers.timers.clear();
  FakeWorker.handler = replyAll;
  const exampleEditor = editorFactory.created[0];
  exampleEditor.edit("say 99\n");
  timers.run(400);
  const exampleKey = "basics.second#example-7";
  assert.equal(storedDrafts()[exampleKey], "say 99\n");

  const progressDoc = storedProgress();
  progressDoc.lessons["basics.third"] = { visited: true, attempted: false, completed: false };
  storage.setItem(PROGRESS_KEY, JSON.stringify(progressDoc));
  const drafts = storedDrafts();
  drafts["basics.third#example-0"] = "keep";
  storage.setItem(DRAFTS_KEY, JSON.stringify(drafts));

  const resetButton = footer().querySelector(".reset-lesson");
  env.window.confirm = () => false;
  resetButton.click();
  assert.equal(env.location.reloads, 0);
  assert.equal(storedDrafts()[exampleKey], "say 99\n");
  assert.equal(storedProgress().lessons["basics.second.ex1"].completed, true);

  env.window.confirm = () => true;
  resetButton.click();
  assert.equal(env.location.reloads, 1);
  const after = storedProgress().lessons;
  assert.equal(after["basics.second"], undefined);
  assert.equal(after["basics.second.ex1"], undefined);
  assert.deepEqual(after["basics.third"], { visited: true, attempted: false, completed: false });
  const draftsAfter = storedDrafts();
  assert.equal(draftsAfter[exampleKey], undefined);
  assert.equal(draftsAfter["basics.third#example-0"], "keep");
});

test("a reading-only lesson has no five-line pager side, starts visited, and completes with Mark complete", async () => {
  const p = makePage();
  const s = new MemoryStorage();
  const f = makeFetch({ course, lessons });
  installPageGlobals({
    documentMock: p.doc,
    storage: s,
    timers: new FakeTimers(),
    fetchMock: f.fetchMock,
    pathname: "/lesson/basics.first",
    confirm: () => true,
    workerHandler: (message) => replyAll(message),
  });
  await import("../src/lesson.js?reading");
  await flushAsync(10);

  assert.equal(p.doc.title, "First Lesson · Learn Lagom");
  const pagerNodes = p.main.querySelectorAll(".pager");
  assert.equal(pagerNodes.length, 2);
  for (const pager of pagerNodes) {
    assert.equal(pager.children[0].className, "pager-link pager-empty");
    assert.equal(pager.children[0].textContent, "");
    assert.equal(pager.children[1].className, "pager-link next");
    assert.equal(pager.children[1].href, "/lesson/basics.second");
    assert.equal(pager.children[1].children[1].textContent, "Second Lesson");
  }
  const crumbs = p.main.children[0];
  assert.deepEqual(
    crumbs.querySelectorAll("a").map((link) => [link.getAttribute("href"), link.textContent]),
    [
      ["/", "Course"],
      ["/#basics", "Basics"],
    ],
  );
  const body = p.main.querySelector(".lesson-body");
  assert.equal(body.children.length, 1);
  assert.equal(body.children[0].textContent, "Just read.");
  const status = p.main.querySelector('[role="status"]');
  assert.equal(status.textContent, "Status: Visited");
  const foot = p.main.querySelector(".lesson-foot");
  const notes = foot.querySelectorAll("p.note");
  assert.equal(notes.length, 1, "no finish-every-exercise note on a reading lesson");
  assert.match(notes[0].textContent, /kept only in this browser/);
  const mark = foot.querySelector(".mark-complete");
  assert.equal(mark.textContent, "Mark complete");
  assert.equal(mark.disabled, false);

  mark.click();
  assert.equal(status.textContent, "Status: Completed");
  assert.equal(mark.disabled, true);
  assert.equal(mark.textContent, "Completed");
  assert.equal(storedProgress().lessons["basics.first"].completed, true);
  const row = p.sidebar
    .querySelectorAll(".side-lesson")
    .find((item) => item.querySelector(".side-link").getAttribute("aria-current") === "page");
  assert.equal(row.className, "side-lesson lesson-completed");

  const reset = foot.querySelector(".reset-lesson");
  reset.click();
  assert.equal(storedProgress().lessons["basics.first"], undefined);
});

async function errorPage(query, { pathname, failCourse = false, failLesson = null } = {}) {
  const p = makePage();
  const f = makeFetch({ course, lessons, failCourse, failLesson });
  installPageGlobals({
    documentMock: p.doc,
    storage: new MemoryStorage(),
    timers: new FakeTimers(),
    fetchMock: f.fetchMock,
    pathname,
    workerHandler: (message) => replyAll(message),
  });
  await import(`../src/lesson.js?${query}`);
  await flushAsync(8);
  assert.equal(p.main.children.length, 1);
  const alert = p.main.children[0];
  assert.equal(alert.className, "error");
  assert.equal(alert.getAttribute("role"), "alert");
  return { text: alert.textContent, title: p.doc.title, fetchState: f };
}

test("an unknown lesson id shows an error naming the id", async () => {
  const result = await errorPage("missing", { pathname: "/lesson/nope" });
  assert.equal(result.title, "");
  assert.equal(result.text, 'This page could not load. There is no lesson called "nope".');
});

test("a URL with no lesson id shows the empty-id error", async () => {
  const result = await errorPage("no-id", { pathname: "/" });
  assert.equal(result.text, 'This page could not load. There is no lesson called "".');
});

test("a lesson file fetch failure shows the URL and status", async () => {
  const result = await errorPage("lesson-fail", {
    pathname: "/lesson/basics.second",
    failLesson: "basics.second",
  });
  assert.equal(
    result.text,
    "This page could not load. Could not load /content/lessons/basics.second.json (500).",
  );
});

test("a course fetch failure shows the course URL and status", async () => {
  const result = await errorPage("course-fail", {
    pathname: "/lesson/basics.second",
    failCourse: true,
  });
  assert.equal(result.text, "This page could not load. Could not load /content/course.json (500).");
});
