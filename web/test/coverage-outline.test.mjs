import { test } from "node:test";
import assert from "node:assert/strict";
import {
  FakeTimers,
  MemoryStorage,
  flushAsync,
  installPageGlobals,
  makeFetch,
  makePage,
  storageWithProgress,
} from "./pages-harness.mjs";

const blobs = [];
const revoked = [];
const timers = new FakeTimers();
const page = makePage();
const storage = storageWithProgress({
  lessons: {
    "basics.print": { visited: true, attempted: false, completed: true },
    "basics.ask": { visited: true, attempted: true, completed: false },
  },
});
const fetchState = makeFetch();
const env = installPageGlobals({
  documentMock: page.doc,
  storage,
  timers,
  fetchMock: fetchState.fetchMock,
  createObjectURL: (blob) => {
    blobs.push(blob);
    return "blob:export-1";
  },
  revokeObjectURL: (url) => revoked.push(url),
});
await import("../src/outline.js");
await flushAsync(8);

function exportButton() {
  return page.main.children[3].querySelector(".row").children[0];
}

function importInput() {
  return page.doc.querySelector("#import-file");
}

function importStatus() {
  return page.main.children[3].querySelectorAll("p.meta")[1];
}

function lessonItems() {
  return page.main.children[2].querySelectorAll(".lesson");
}

function sideRows() {
  return page.sidebar.querySelectorAll(".side-lesson");
}

test("the outline renders the hero, M3 cards, topics, progress meter, tools, and links", () => {
  assert.equal(page.doc.title, "Tiny Course");
  assert.equal(page.main.children.length, 5);

  const [hero, m3, topics, tools, practiceLink] = page.main.children;

  assert.equal(hero.className, "hero");
  assert.equal(hero.querySelector(".hero-kicker").textContent, "Simple syntax, not a simple language");
  assert.equal(hero.querySelector("h1").textContent, "Tiny Course");
  assert.match(hero.querySelector(".hero-lead").textContent, /Learn Lagom one short idea at a time/);
  const heroLinks = hero.querySelector(".hero-actions").children;
  assert.deepEqual(
    heroLinks.map((link) => [link.textContent, link.href, link.className]),
    [
      ["Start learning", "/lesson/basics.print", "hero-button"],
      ["Open the playground", "/practice", "hero-button ghost"],
      ["Browse the reference", "/reference", "hero-button ghost"],
    ],
  );
  assert.equal(heroLinks[0].tagName, "a");

  assert.equal(m3.className, "m3-strip");
  assert.equal(m3.getAttribute("aria-labelledby"), "m3-heading");
  assert.equal(m3.querySelector("h2").getAttribute("id"), "m3-heading");
  assert.equal(m3.querySelector("h2").textContent, "New in phase M3: reach");
  const cards = m3.querySelectorAll(".m3-card");
  assert.deepEqual(
    cards.map((card) => [card.href, card.querySelector("h3").textContent]),
    [
      ["/lesson/interop.libraries", "Reaching into C"],
      ["/lesson/expert.owning", "Expert-level control"],
      ["/lesson/tools.property", "Tools for real programs"],
    ],
  );
  assert.match(cards[0].querySelector("p").textContent, /Declare C functions/);
  assert.match(cards[1].querySelector("p").textContent, /Owning regions/);
  assert.match(cards[2].querySelector("p").textContent, /Property tests/);

  assert.equal(topics.className, "topics");
  assert.equal(topics.children.length, 2);
  const sections = topics.querySelectorAll(".topic");
  assert.deepEqual(
    sections.map((section) => [section.getAttribute("id"), section.querySelector("h2").textContent]),
    [
      ["basics", "Basics"],
      ["next", "Next Steps"],
    ],
  );
  const items = lessonItems();
  assert.deepEqual(
    items.map((item) => [item.className, item.querySelector(".lesson-title").textContent, item.querySelector(".lesson-title").href]),
    [
      ["lesson lesson-completed", "Print", "/lesson/basics.print"],
      ["lesson lesson-attempted", "Ask", "/lesson/basics.ask"],
      ["lesson lesson-not-started", "More", "/lesson/next.more"],
    ],
  );
  assert.deepEqual(
    items.map((item) => item.querySelector(".objective").textContent),
    ["Say hello", "Ask a question", "Go further"],
  );
  assert.deepEqual(
    items.map((item) => item.querySelector("p.meta").textContent),
    ["About 3 min · Completed", "About 4 min · Attempted", "About 5 min · Not started"],
  );
  assert.deepEqual(
    items.map((item) => item.querySelector(".state").textContent),
    ["Completed", "Attempted", "Not started"],
  );

  assert.equal(tools.className, "progress-tools");
  assert.equal(tools.getAttribute("aria-labelledby"), "progress-heading");
  assert.equal(tools.querySelector("h2").textContent, "Your progress");
  const meter = tools.querySelector(".progress-meter");
  assert.equal(meter.getAttribute("role"), "progressbar");
  assert.equal(meter.getAttribute("aria-valuemin"), "0");
  assert.equal(meter.getAttribute("aria-valuemax"), "3");
  assert.equal(meter.getAttribute("aria-valuenow"), "1");
  assert.equal(meter.getAttribute("aria-label"), "Lessons completed");
  assert.equal(meter.querySelector(".progress-fill").style.width, "33%");
  const metas = tools.querySelectorAll("p.meta");
  assert.equal(metas[0].textContent, "1 of 3 lessons completed.");
  assert.equal(metas[1].getAttribute("role"), "status");
  assert.equal(tools.querySelector("p.note").className, "note");
  assert.match(tools.querySelector("p.note").textContent, /kept only in this browser/);

  const row = tools.querySelector(".row");
  assert.deepEqual(
    row.children.map((child) => child.tagName),
    ["button", "label", "input"],
  );
  assert.equal(row.children[0].textContent, "Export progress");
  assert.equal(row.children[1].textContent, "Import progress…");
  assert.equal(row.children[1].getAttribute("for"), "import-file");
  const input = row.children[2];
  assert.equal(input.getAttribute("id"), "import-file");
  assert.equal(input.getAttribute("type"), "file");
  assert.equal(input.getAttribute("accept"), "application/json,.json");
  assert.equal(input.className, "sr-only");
  assert.equal(input.getAttribute("aria-label"), "Progress file to import");

  assert.equal(practiceLink.className, "practice-link");
  assert.equal(practiceLink.querySelector("a").href, "/practice");
  assert.equal(practiceLink.querySelector("a").textContent, "Open the practice playground");

  const tabs = page.topicBar.querySelectorAll(".topic-tab");
  assert.equal(tabs.length, 2);
  assert.ok(tabs.every((tab) => tab.getAttribute("aria-current") === null));

  const rows = sideRows();
  assert.deepEqual(
    rows.map((rowNode) => rowNode.className),
    ["side-lesson lesson-completed", "side-lesson lesson-attempted", "side-lesson lesson-not-started"],
  );
  assert.ok(page.sidebar.querySelectorAll(".side-link").every((link) => link.getAttribute("aria-current") === null));
  assert.ok(fetchState.requests.includes("/content/course.json"));
  assert.ok(fetchState.requests.includes("/content/lessons/next.more.json"));
});

test("exporting progress downloads the JSON and revokes the URL after one second", async () => {
  const appended = [];
  const body = page.doc.body;
  const originalAppend = body.append.bind(body);
  body.append = (...nodes) => {
    appended.push(...nodes);
    return originalAppend(...nodes);
  };

  exportButton().click();
  body.append = originalAppend;

  assert.equal(appended.length, 1);
  const link = appended[0];
  assert.equal(link.tagName, "a");
  assert.equal(link.href, "blob:export-1");
  assert.equal(link.getAttribute("download"), "lagom-progress.json");
  assert.equal(link.clicked, 1, "the link was clicked");
  assert.equal(link.parentNode, null, "the link is removed after the click");
  assert.equal(body.children.length, 0);

  assert.equal(blobs.length, 1);
  assert.equal(blobs[0].type, "application/json");
  const exported = JSON.parse(await blobs[0].text());
  assert.equal(exported.format, "lagom-progress");
  assert.equal(exported.version, 1);
  assert.equal(exported.lessons["basics.print"].completed, true);
  assert.equal(exported.lessons["basics.ask"].attempted, true);
  assert.deepEqual(exported.drafts, {});

  assert.equal(revoked.length, 0);
  assert.equal(timers.pending.length, 1);
  timers.run(999);
  assert.deepEqual(revoked, [], "not revoked before 1000ms");
  timers.run(1);
  assert.deepEqual(revoked, ["blob:export-1"]);
  assert.equal(timers.pending.length, 0);
});

test("importing a progress file merges it, updates the list and meter, and refreshes the sidebar", async () => {
  const input = importInput();
  input.value = "C:\\fakepath\\progress.json";
  input.files = [
    {
      text: async () =>
        JSON.stringify({
          format: "lagom-progress",
          version: 1,
          lessons: {
            "next.more": { visited: true, attempted: false, completed: true },
            "basics.print": { visited: false, attempted: false, completed: false },
          },
          drafts: { "practice.scratch": "say imported\n" },
        }),
    },
  ];
  await input.dispatch("change");

  assert.equal(
    importStatus().textContent,
    "Imported progress for 2 lessons and 1 saved drafts. Progress already in this browser is kept.",
  );
  assert.equal(input.value, "", "the file input is cleared");

  const tools = page.main.children[3];
  const meter = tools.querySelector(".progress-meter");
  assert.equal(meter.getAttribute("aria-valuenow"), "2");
  assert.equal(meter.querySelector(".progress-fill").style.width, "67%");
  assert.equal(tools.querySelector("p.meta").textContent, "2 of 3 lessons completed.");

  assert.deepEqual(
    lessonItems().map((item) => item.className),
    ["lesson lesson-completed", "lesson lesson-attempted", "lesson lesson-completed"],
  );
  assert.deepEqual(
    sideRows().map((row) => row.className),
    ["side-lesson lesson-completed", "side-lesson lesson-attempted", "side-lesson lesson-completed"],
  );

  const progress = JSON.parse(storage.getItem("lagom.progress.v1"));
  assert.equal(progress.lessons["basics.print"].completed, true, "existing completion is kept");
  assert.equal(progress.lessons["next.more"].completed, true);
  assert.equal(JSON.parse(storage.getItem("lagom.drafts.v1"))["practice.scratch"], "say imported\n");
});

test("importing a bad file shows the error and changes nothing", async () => {
  const input = importInput();
  const beforeMeter = page.main.children[3].querySelector(".progress-meter").getAttribute("aria-valuenow");

  input.value = "bad.json";
  input.files = [{ text: async () => '{"format":"other","version":1}' }];
  await input.dispatch("change");
  assert.match(
    importStatus().textContent,
    /^Could not import that file\. .*not a Lagom progress export/,
  );
  assert.equal(input.value, "");
  assert.equal(page.main.children[3].querySelector(".progress-meter").getAttribute("aria-valuenow"), beforeMeter);

  input.value = "broken.json";
  input.files = [{ text: async () => "{bad json" }];
  await input.dispatch("change");
  assert.match(importStatus().textContent, /^Could not import that file\. /);
  assert.equal(input.value, "");
  assert.equal(page.main.children[3].querySelector(".progress-meter").getAttribute("aria-valuenow"), beforeMeter);
  assert.deepEqual(
    lessonItems().map((item) => item.className),
    ["lesson lesson-completed", "lesson lesson-attempted", "lesson lesson-completed"],
  );
});

test("choosing no file leaves the status and input alone", async () => {
  const input = importInput();
  const statusBefore = importStatus().textContent;
  input.value = "keep-me";
  input.files = [];
  await input.dispatch("change");
  assert.equal(input.value, "keep-me");
  assert.equal(importStatus().textContent, statusBefore);
});

test("a course load failure shows the page error", async () => {
  const failPage = makePage();
  const fetchState = makeFetch({ failCourse: true });
  installPageGlobals({
    documentMock: failPage.doc,
    fetchMock: fetchState.fetchMock,
    timers: new FakeTimers(),
    storage: new MemoryStorage(),
  });
  await import("../src/outline.js?fail");
  await flushAsync(6);
  assert.equal(failPage.doc.title, "");
  assert.equal(failPage.main.children.length, 1);
  const alert = failPage.main.children[0];
  assert.equal(alert.className, "error");
  assert.equal(alert.getAttribute("role"), "alert");
  assert.equal(alert.textContent, "This page could not load. Could not load /content/course.json (500).");
  assert.equal(failPage.sidebar.children.length, 0);
  assert.equal(failPage.topicBar.children.length, 0);
});
