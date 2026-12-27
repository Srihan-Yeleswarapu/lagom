import { test } from "node:test";
import assert from "node:assert/strict";
import {
  FakeTimers,
  MemoryStorage,
  flushAsync,
  installPageGlobals,
  makeFetch,
  makePage,
  tinyReference,
} from "./pages-harness.mjs";

const page = makePage();
const fetchState = makeFetch();
installPageGlobals({
  documentMock: page.doc,
  fetchMock: fetchState.fetchMock,
  timers: new FakeTimers(),
  storage: new MemoryStorage(),
});
await import("../src/reference.js");
await flushAsync(6);

const sections = () => page.main.querySelectorAll(".reference-section");

test("the reference renders the title, sections, tables, command table, and links", () => {
  assert.equal(page.doc.title, "Reference Guide · Learn Lagom");
  assert.equal(page.main.children.length, 6);
  const [header, toc, ...rest] = page.main.children;
  const practiceLink = rest.pop();
  const sectionNodes = rest;
  assert.equal(sectionNodes.length, 3);

  assert.equal(header.className, "page-head");
  const crumbs = header.querySelector(".crumbs");
  assert.equal(crumbs.querySelector("a").href, "/");
  assert.equal(crumbs.querySelector("a").textContent, "Course");
  assert.equal(crumbs.textContent, "Course › Reference");
  assert.equal(header.querySelector("h1").textContent, "Reference Guide");
  assert.equal(header.querySelector(".lead").textContent, "Every word in one place.");

  assert.equal(toc.tagName, "nav");
  assert.equal(toc.getAttribute("aria-label"), "Reference sections");
  const tocLinks = toc.querySelectorAll("a");
  assert.deepEqual(
    tocLinks.map((link) => [link.href, link.textContent]),
    [
      ["#words", "Words"],
      ["#types", "Types"],
      ["#commands", "Command line"],
    ],
  );

  const words = sectionNodes[0];
  assert.equal(words.getAttribute("id"), "words");
  assert.equal(words.getAttribute("aria-labelledby"), "words-heading");
  const wordsHeading = words.querySelector("h2");
  assert.equal(wordsHeading.getAttribute("id"), "words-heading");
  assert.equal(wordsHeading.textContent, "Words");
  assert.equal(words.querySelector("p").textContent, "The core words.");
  const wordsTable = words.querySelector(".ref-table");
  assert.equal(wordsTable.querySelector("thead").children[0].children.length, 2);
  assert.deepEqual(
    wordsTable.querySelector("thead").querySelectorAll("th").map((th) => [th.textContent, th.getAttribute("scope")]),
    [
      ["Word", "col"],
      ["What it does", "col"],
    ],
  );
  const wordRows = wordsTable.querySelector("tbody").children;
  assert.equal(wordRows.length, 2);
  assert.equal(wordRows[0].children[0].className, "ref-word");
  assert.equal(wordRows[0].children[0].textContent, "say");
  assert.equal(wordRows[0].children[1].className, "");
  assert.equal(wordRows[0].children[1].textContent, "Print text.");
  assert.equal(wordRows[1].children[0].textContent, "ask");
  assert.equal(wordRows[1].children[1].textContent, "Read text.");

  const types = sectionNodes[1];
  assert.equal(types.getAttribute("id"), "types");
  assert.equal(types.children.length, 2, "sections without an intro have only a heading and a table");
  assert.equal(types.children[0].textContent, "Types");
  assert.equal(types.querySelector("tbody").children.length, 1);
  assert.equal(types.querySelector("tbody").children[0].children[0].textContent, "number");

  const commands = sectionNodes[2];
  assert.equal(commands.getAttribute("id"), "commands");
  assert.equal(commands.getAttribute("aria-labelledby"), "commands-heading");
  const commandsHeading = commands.querySelector("h2");
  assert.equal(commandsHeading.getAttribute("id"), "commands-heading");
  assert.equal(commandsHeading.textContent, "Command line");
  assert.match(commands.querySelector("p").textContent, /works from any directory on a single \.lagom file/);
  const commandTable = commands.querySelector(".ref-table");
  assert.deepEqual(
    commandTable.querySelector("thead").querySelectorAll("th").map((th) => th.textContent),
    ["Command", "What it does"],
  );
  const commandRows = commandTable.querySelector("tbody").children;
  assert.equal(commandRows.length, 2);
  assert.equal(commandRows[0].children[0].textContent, "lagom run");
  assert.equal(commandRows[0].children[0].className, "", "the command column is not a word column");
  assert.equal(commandRows[0].children[1].textContent, "Run a program.");
  assert.equal(commandRows[1].children[0].textContent, "lagom check");
  assert.equal(commandRows[1].children[1].textContent, "Check a program.");

  assert.equal(practiceLink.className, "practice-link");
  assert.equal(practiceLink.textContent, "New to Lagom? Start with the course or open the playground.");
  const footerLinks = practiceLink.querySelectorAll("a");
  assert.deepEqual(
    footerLinks.map((link) => [link.href, link.textContent]),
    [
      ["/", "Start with the course"],
      ["/practice", "open the playground"],
    ],
  );

  const tabs = page.topicBar.querySelectorAll(".topic-tab");
  assert.equal(tabs.length, 2);
  assert.ok(tabs.every((tab) => tab.getAttribute("aria-current") === null));
  assert.equal(fetchState.requests.filter((url) => url === "/content/reference.json").length, 1);
  assert.ok(fetchState.requests.includes("/content/course.json"));
  assert.equal(sections().length, 3);
  assert.equal(tinyReference.sections.length, 2);
});

test("a reference fetch failure shows the reference error", async () => {
  const failPage = makePage();
  const failFetch = makeFetch({ failReference: true });
  installPageGlobals({
    documentMock: failPage.doc,
    fetchMock: failFetch.fetchMock,
    timers: new FakeTimers(),
    storage: new MemoryStorage(),
  });
  await import("../src/reference.js?fail-reference");
  await flushAsync(6);
  assert.equal(failPage.doc.title, "");
  assert.equal(failPage.main.children.length, 1);
  const alert = failPage.main.children[0];
  assert.equal(alert.className, "error");
  assert.equal(alert.getAttribute("role"), "alert");
  assert.equal(alert.textContent, "This page could not load. Could not load the reference (500).");
  assert.equal(failPage.topicBar.children.length, 0);
});

test("a course fetch failure shows the course error", async () => {
  const failPage = makePage();
  const failFetch = makeFetch({ failCourse: true });
  installPageGlobals({
    documentMock: failPage.doc,
    fetchMock: failFetch.fetchMock,
    timers: new FakeTimers(),
    storage: new MemoryStorage(),
  });
  await import("../src/reference.js?fail-course");
  await flushAsync(6);
  assert.equal(failPage.main.children.length, 1);
  const alert = failPage.main.children[0];
  assert.equal(alert.textContent, "This page could not load. Could not load /content/course.json (500).");
  assert.equal(failPage.topicBar.children.length, 0);
});
