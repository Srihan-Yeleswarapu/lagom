import { test } from "node:test";
import assert from "node:assert/strict";
import { h } from "../src/dom.js";
import { mountSearch } from "../src/search.js";
import { progress } from "../src/runtime.js";
import { mountSidebar, mountTopicBar, progressNote, showLoadError } from "../src/chrome.js";

// A small DOM stand-in for the pieces the page modules use.
class FakeNode {
  constructor(tag) {
    this.tagName = String(tag).toLowerCase();
    this.children = [];
    this.parentNode = null;
    this.attrs = {};
    this.listeners = new Map();
    this.dataset = {};
    this.style = {};
    this.className = "";
    this._text = "";
    this.hidden = false;
    this.value = "";
    this.disabled = false;
    this.open = false;
    this.scrollTop = 0;
    this.scrollHeight = 0;
    this.focused = false;
    this.rectTop = 0;
  }
  append(...nodes) {
    for (const node of nodes) {
      if (node && typeof node === "object") {
        if (node.parentNode) node.parentNode.removeChild(node);
        node.parentNode = this;
      }
      this.children.push(node);
    }
  }
  get textContent() {
    const own = this._text ?? "";
    return own + this.children.map((child) => (child && typeof child === "object" ? child.textContent ?? "" : String(child))).join("");
  }
  set textContent(value) {
    this._text = String(value);
    for (const child of this.children) {
      if (child && typeof child === "object" && child.parentNode === this) child.parentNode = null;
    }
    this.children = [];
  }
  replaceChildren(...nodes) {
    for (const child of this.children) {
      if (child && typeof child === "object" && child.parentNode === this) child.parentNode = null;
    }
    this.children = [];
    this._text = "";
    this.append(...nodes);
  }
  removeChild(node) {
    const at = this.children.indexOf(node);
    if (at >= 0) {
      this.children.splice(at, 1);
      node.parentNode = null;
    }
  }
  remove() {
    if (this.parentNode) this.parentNode.removeChild(this);
  }
  setAttribute(name, value) {
    const text = value === true ? "" : String(value);
    this.attrs[name] = text;
    if (name === "hidden" || name === "disabled" || name === "open") this[name] = text !== "false";
  }
  getAttribute(name) {
    return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
  }
  get href() {
    return this.attrs.href ?? "";
  }
  set href(value) {
    this.attrs.href = String(value);
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  async dispatch(type, event = {}) {
    const evt = {
      target: this,
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
      ...event,
    };
    for (const fn of this.listeners.get(type) ?? []) await fn(evt);
    return evt;
  }
  focus() {
    this.focused = true;
  }
  contains(node) {
    if (node === this) return true;
    return this.children.some((child) => child && child.contains?.(node));
  }
  getBoundingClientRect() {
    return { top: this.rectTop };
  }
  descendants() {
    const out = [];
    for (const child of this.children) {
      if (child instanceof FakeNode) {
        out.push(child);
        out.push(...child.descendants());
      }
    }
    return out;
  }
  matches(selector) {
    const tag = selector.match(/^([a-z][a-z0-9-]*)/);
    if (tag && this.tagName !== tag[1]) return false;
    const id = selector.match(/#([A-Za-z0-9_-]+)/);
    if (id && this.getAttribute("id") !== id[1]) return false;
    for (const m of selector.matchAll(/\.([A-Za-z0-9_-]+)/g)) {
      if (!this.className.split(/\s+/).includes(m[1])) return false;
    }
    for (const m of selector.matchAll(/\[([^=\]]+)="([^"]*)"\]/g)) {
      if (this.getAttribute(m[1]) !== m[2]) return false;
    }
    return true;
  }
  querySelector(selector) {
    return this.descendants().find((node) => node.matches(selector)) ?? null;
  }
  querySelectorAll(selector) {
    return this.descendants().filter((node) => node.matches(selector));
  }
}

function makeDocument(selectors = {}) {
  const docListeners = new Map();
  return {
    body: new FakeNode("body"),
    createElement: (tag) => new FakeNode(tag),
    createTextNode: (text) => {
      const node = new FakeNode("#text");
      node.textContent = String(text);
      return node;
    },
    querySelector: (selector) => selectors[selector] ?? null,
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of docListeners.get(type) ?? []) fn(event);
    },
  };
}

async function withDom(selectors, fn) {
  const hadNode = Object.prototype.hasOwnProperty.call(globalThis, "Node");
  const previousNode = globalThis.Node;
  const hadDocument = Object.prototype.hasOwnProperty.call(globalThis, "document");
  const previousDocument = globalThis.document;
  const documentMock = makeDocument(selectors);
  globalThis.Node = FakeNode;
  globalThis.document = documentMock;
  try {
    return await fn(documentMock);
  } finally {
    if (hadNode) globalThis.Node = previousNode;
    else delete globalThis.Node;
    if (hadDocument) globalThis.document = previousDocument;
    else delete globalThis.document;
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

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

// ---------------------------------------------------------------------------
// dom.js: h()
// ---------------------------------------------------------------------------

test("h creates an element and applies class, text, dataset, and attributes", async () => {
  await withDom({}, () => {
    const node = h("p", {
      className: "lead",
      text: "Hello",
      dataset: { lesson: "a", n: "1" },
      id: "msg",
      "aria-label": "A message",
      tabindex: 0,
    });
    assert.equal(node.tagName, "p");
    assert.equal(node.className, "lead");
    assert.equal(node.textContent, "Hello");
    assert.deepEqual(node.dataset, { lesson: "a", n: "1" });
    assert.equal(node.getAttribute("id"), "msg");
    assert.equal(node.getAttribute("aria-label"), "A message");
    assert.equal(node.getAttribute("tabindex"), "0");
  });
});

test("h skips null, undefined, and false props, and sets true as an empty attribute", async () => {
  await withDom({}, () => {
    const node = h("input", {
      type: "text",
      disabled: true,
      hidden: false,
      minlength: null,
      autocorrect: undefined,
      placeholder: "",
    });
    assert.equal(node.getAttribute("type"), "text");
    assert.equal(node.getAttribute("disabled"), "");
    assert.equal(node.getAttribute("hidden"), null);
    assert.equal(node.getAttribute("minlength"), null);
    assert.equal(node.getAttribute("autocorrect"), null);
    assert.equal(node.getAttribute("placeholder"), "");
    assert.equal(node.disabled, true, "a true boolean attribute reaches the property");
  });
});

test("h registers on<event> functions as listeners and keeps non-functions as attributes", async () => {
  await withDom({}, () => {
    const clicked = [];
    const node = h("button", {
      onclick: () => clicked.push("click"),
      onkeydown: (e) => clicked.push(`key:${e.key}`),
      onhover: "not a function",
    });
    assert.equal(node.getAttribute("onhover"), "not a function");
    node.dispatch("click");
    node.dispatch("keydown", { key: "Enter" });
    assert.deepEqual(clicked, ["click", "key:Enter"]);
    assert.equal(node.listeners.get("click").length, 1);
    assert.equal(node.listeners.has("hover"), false);
  });
});

test("h appends strings, numbers, nodes, and flattened arrays, and skips falsy children", async () => {
  await withDom({}, () => {
    const child = h("span", { text: "child" });
    const node = h(
      "div",
      {},
      "a",
      child,
      0,
      "",
      null,
      undefined,
      false,
      ["b", "c"],
    );
    assert.equal(node.children.length, 6);
    assert.equal(node.children[0].tagName, "#text");
    assert.equal(node.children[0].textContent, "a");
    assert.equal(node.children[1], child, "an existing node keeps its identity");
    assert.equal(node.children[2].textContent, "0");
    assert.equal(node.children[3].textContent, "");
    assert.equal(node.children[4].textContent, "b");
    assert.equal(node.children[5].textContent, "c");
    // A nested array is flattened one level; it becomes a text node.
    const nested = h("div", {}, [["x"]]);
    assert.equal(nested.children.length, 1);
    assert.equal(nested.children[0].tagName, "#text");
    assert.equal(nested.children[0].textContent, "x");
  });
});

test("h works with omitted or null props and never parses child text as HTML", async () => {
  await withDom({}, () => {
    const br = h("br");
    assert.equal(br.tagName, "br");
    assert.equal(br.children.length, 0);
    const br2 = h("br", null);
    assert.equal(br2.tagName, "br");
    const p = h("p", {}, "<b>not bold</b>");
    assert.equal(p.children.length, 1);
    assert.equal(p.children[0].tagName, "#text");
    assert.equal(p.children[0].textContent, "<b>not bold</b>");
    assert.equal(p.querySelector("b"), null, "no markup was parsed");
  });
});

// ---------------------------------------------------------------------------
// search.js: mountSearch
// ---------------------------------------------------------------------------

const searchCourseData = {
  title: "Tiny",
  topics: [
    {
      id: "t",
      title: "Topic",
      lessons: ["a", "b"],
    },
  ],
};
const searchLessonData = {
  a: { id: "a", title: "Apple", objective: "fruit" },
  b: { id: "b", title: "Banana", objective: "apple" },
};

function mountSearchHarness({ failFirst = false } = {}) {
  const host = new FakeNode("section");
  const documentMock = makeDocument({ "#site-search": host });
  const requests = [];
  let failing = failFirst;
  const fetchMock = async (url) => {
    requests.push(url);
    if (failing) return { ok: false, status: 503 };
    if (url === "/content/course.json") {
      return { ok: true, status: 200, async json() { return searchCourseData; } };
    }
    const id = url.match(/lessons\/(.*)\.json$/)?.[1];
    const lesson = searchLessonData[id];
    return { ok: Boolean(lesson), status: lesson ? 200 : 404, async json() { return lesson; } };
  };
  return { host, documentMock, requests, fetchMock, setFailing: (v) => (failing = v) };
}

async function withSearchDom(harness, fn) {
  return withDom({ "#site-search": harness.host }, async () => {
    await withGlobal("fetch", harness.fetchMock, fn);
  });
}

test("mountSearch does nothing when #site-search is absent", async () => {
  await withDom({}, () => {
    assert.doesNotThrow(() => mountSearch());
  });
});

test("mountSearch builds the search box closed and with accessible attributes", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, () => {
    mountSearch();
    assert.equal(harness.host.children.length, 1);
    const box = harness.host.children[0];
    assert.equal(box.className, "site-search-box");
    assert.equal(box.getAttribute("role"), "search");
    const input = box.children[0];
    const results = box.children[1];
    assert.equal(input.tagName, "input");
    assert.equal(input.getAttribute("type"), "search");
    assert.equal(input.getAttribute("id"), "site-search-input");
    assert.equal(input.getAttribute("placeholder"), "Search lessons");
    assert.equal(input.getAttribute("aria-controls"), "site-search-results");
    assert.equal(input.getAttribute("aria-expanded"), "false");
    assert.equal(results.tagName, "ul");
    assert.equal(results.className, "search-results");
    assert.equal(results.getAttribute("aria-live"), "polite");
    assert.equal(results.hidden, true);
    assert.equal(harness.requests.length, 0, "no lessons load until the learner types");
  });
});

test("a blank query hides results without fetching", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, async () => {
    mountSearch();
    const box = harness.host.children[0];
    const input = box.children[0];
    const results = box.children[1];
    results.hidden = false;
    input.value = "   ";
    await input.dispatch("input");
    assert.equal(harness.requests.length, 0);
    assert.equal(results.hidden, true);
    assert.equal(input.getAttribute("aria-expanded"), "false");
  });
});

test("typing loads lessons once, shows matches with links and topic names", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, async () => {
    mountSearch();
    const box = harness.host.children[0];
    const input = box.children[0];
    const results = box.children[1];
    input.value = "apple";
    await input.dispatch("input");
    assert.deepEqual(harness.requests, [
      "/content/course.json",
      "/content/lessons/a.json",
      "/content/lessons/b.json",
    ]);
    assert.equal(results.hidden, false);
    assert.equal(input.getAttribute("aria-expanded"), "true");
    assert.equal(results.children.length, 2);
    const first = results.children[0];
    assert.equal(first.tagName, "li");
    assert.equal(first.children[0].tagName, "a");
    assert.equal(first.children[0].href, "/lesson/a");
    assert.equal(first.children[0].textContent, "Apple");
    assert.equal(first.children[1].className, "search-topic");
    assert.equal(first.children[1].textContent, "Topic");
    const second = results.children[1];
    assert.equal(second.children[0].href, "/lesson/b");
    assert.equal(second.children[0].textContent, "Banana");

    // A second query reuses the cached lessons.
    input.value = "banana";
    await input.dispatch("input");
    assert.equal(harness.requests.length, 3, "lessons are not fetched again");
    assert.equal(results.children.length, 1);
    assert.equal(results.children[0].children[0].href, "/lesson/b");
  });
});

test("a query with no matches shows the empty message", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, async () => {
    mountSearch();
    const box = harness.host.children[0];
    const input = box.children[0];
    const results = box.children[1];
    input.value = "zzz";
    await input.dispatch("input");
    assert.equal(results.hidden, false);
    assert.equal(results.children.length, 1);
    assert.equal(results.children[0].className, "search-empty");
    assert.equal(results.children[0].textContent, "No lessons match “zzz”.");
  });
});

test("a fetch failure shows an unavailable message and the next keystroke retries", async () => {
  const harness = mountSearchHarness({ failFirst: true });
  await withSearchDom(harness, async () => {
    mountSearch();
    const box = harness.host.children[0];
    const input = box.children[0];
    const results = box.children[1];
    input.value = "apple";
    await input.dispatch("input");
    assert.equal(results.hidden, false);
    assert.equal(results.children.length, 1);
    assert.equal(results.children[0].className, "search-empty");
    assert.equal(results.children[0].textContent, "Search is unavailable right now.");
    assert.equal(harness.requests.length, 1, "the course load was attempted once");

    harness.setFailing(false);
    await input.dispatch("input");
    assert.equal(results.children.length, 2, "the retry loads and shows matches");
    assert.ok(harness.requests.length > 1);
  });
});

test("Escape clears the search box and hides the results", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, async () => {
    mountSearch();
    const box = harness.host.children[0];
    const input = box.children[0];
    const results = box.children[1];
    input.value = "apple";
    await input.dispatch("input");
    assert.equal(results.hidden, false);
    await input.dispatch("keydown", { key: "Escape" });
    assert.equal(input.value, "");
    assert.equal(results.hidden, true);
    assert.equal(input.getAttribute("aria-expanded"), "false");
  });
});

test("Enter opens the first result, and does nothing when there is no result link", async () => {
  const harness = mountSearchHarness();
  await withSearchDom(harness, async () => {
    await withGlobal("location", { href: "/start" }, async () => {
      mountSearch();
      const box = harness.host.children[0];
      const input = box.children[0];
      input.value = "apple";
      await input.dispatch("input");
      const event = await input.dispatch("keydown", { key: "Enter" });
      assert.equal(event.defaultPrevented, true);
      assert.equal(globalThis.location.href, "/lesson/a");

      globalThis.location.href = "/stay";
      input.value = "zzz";
      await input.dispatch("input");
      const empty = await input.dispatch("keydown", { key: "Enter" });
      assert.equal(empty.defaultPrevented, false);
      assert.equal(globalThis.location.href, "/stay");
    });
  });
});

test("clicking outside the search closes results, clicking inside keeps them", async () => {
  const harness = mountSearchHarness();
  await withDom({ "#site-search": harness.host }, async (documentMock) => {
    await withGlobal("fetch", harness.fetchMock, async () => {
      mountSearch();
      const box = harness.host.children[0];
      const input = box.children[0];
      const results = box.children[1];
      input.value = "apple";
      await input.dispatch("input");
      assert.equal(results.hidden, false);
      documentMock.dispatch("click", { target: input });
      assert.equal(results.hidden, false, "a click inside the box does not close it");
      documentMock.dispatch("click", { target: new FakeNode("div") });
      assert.equal(results.hidden, true, "a click outside closes the results");
    });
  });
});

// ---------------------------------------------------------------------------
// chrome.js
// ---------------------------------------------------------------------------

test("progressNote says where progress lives and adds a warning only when not persistent", async () => {
  await withDom({}, () => {
    const note = progressNote({ persistent: true });
    assert.equal(note.tagName, "p");
    assert.equal(note.className, "note");
    assert.equal(note.children.length, 1);
    assert.match(note.children[0].textContent, /kept only in this browser/);
    assert.equal(note.querySelector("strong"), null);

    const warning = progressNote({ persistent: false });
    assert.equal(warning.children.length, 2);
    assert.equal(warning.children[1].tagName, "strong");
    assert.match(warning.children[1].textContent, /this browser is not saving data/i);
  });
});

test("showLoadError replaces the container with an alert naming the error", async () => {
  await withDom({}, () => {
    const container = new FakeNode("main");
    container.replaceChildren(h("p", {}, "old content"));
    showLoadError(container, new Error("network down"));
    assert.equal(container.children.length, 1);
    const alert = container.children[0];
    assert.equal(alert.className, "error");
    assert.equal(alert.getAttribute("role"), "alert");
    assert.equal(alert.textContent, "This page could not load. network down");
  });
});

test("mountTopicBar links each topic to its first lesson and marks the active one", async () => {
  const bar = new FakeNode("div");
  await withDom({ "#topic-bar": bar }, () => {
    const course = {
      title: "C",
      topics: [
        { id: "t1", title: "One", lessons: ["l1", "l2"] },
        { id: "t2", title: "Two", lessons: ["l3"] },
      ],
    };
    mountTopicBar(course, "t2");
    const list = bar.children[0];
    assert.equal(list.tagName, "ul");
    assert.equal(list.className, "topic-tabs");
    assert.equal(list.children.length, 2);
    const links = list.children.map((li) => li.children[0]);
    assert.equal(links[0].className, "topic-tab");
    assert.equal(links[0].href, "/lesson/l1");
    assert.equal(links[0].textContent, "One");
    assert.equal(links[0].getAttribute("aria-current"), null);
    assert.equal(links[1].href, "/lesson/l3");
    assert.equal(links[1].textContent, "Two");
    assert.equal(links[1].getAttribute("aria-current"), "page");

    // With no active topic every tab is unmarked.
    mountTopicBar(course, null);
    const linksAgain = bar.children[0].children.map((li) => li.children[0]);
    assert.ok(linksAgain.every((link) => link.getAttribute("aria-current") === null));
  });
});

test("mountTopicBar returns quietly when the topic bar is absent", async () => {
  await withDom({}, () => {
    assert.doesNotThrow(() => mountTopicBar(searchCourseData, "t"));
  });
});

const sidebarCourse = {
  title: "Side",
  topics: [
    { id: "t1", title: "First", lessons: ["side.a", "side.b"] },
    { id: "t2", title: "Second", lessons: ["side.c"] },
  ],
};
const sidebarLessons = {
  "side.a": { id: "side.a", title: "A", objective: "a", body: [{ type: "p", text: "a" }] },
  "side.b": { id: "side.b", title: "B", objective: "b", body: [{ type: "p", text: "b" }] },
  "side.c": { id: "side.c", title: "C", objective: "c", body: [{ type: "p", text: "c" }] },
};

function sidebarFetch({ fail = false } = {}) {
  const requested = [];
  const fetchMock = async (url) => {
    requested.push(url);
    if (fail) return { ok: false, status: 500 };
    const id = decodeURIComponent(url.match(/lessons\/(.*)\.json$/)?.[1] ?? "");
    return { ok: true, status: 200, async json() { return sidebarLessons[id]; } };
  };
  return { requested, fetchMock };
}

async function mountSidebarHarness({ wide = true, fail = false, activeId = "side.b" } = {}) {
  const aside = new FakeNode("aside");
  const media = {
    matches: wide,
    listeners: [],
    addEventListener(event, fn) {
      this.listeners.push({ event, fn });
    },
  };
  const fetchState = sidebarFetch({ fail });
  let refresh = null;
  await withDom({ "#sidebar": aside }, async () => {
    await withGlobal("window", { matchMedia: () => media }, async () => {
      await withGlobal("fetch", fetchState.fetchMock, async () => {
        refresh = mountSidebar(sidebarCourse, activeId);
        await flush();
      });
    });
  });
  return { aside, media, refresh, ...fetchState };
}

test("mountSidebar renders topic sections and marks lesson states and the active lesson", async () => {
  progress.markCompleted("side.a");
  progress.markVisited("side.b");
  progress.clearLesson("side.c");
  const { aside, requested } = await mountSidebarHarness({ activeId: "side.b" });
  assert.deepEqual(requested, [
    "/content/lessons/side.a.json",
    "/content/lessons/side.b.json",
    "/content/lessons/side.c.json",
  ]);
  const details = aside.children[0];
  assert.equal(details.tagName, "details");
  assert.equal(details.className, "side-details");
  assert.equal(details.open, true);
  assert.equal(details.children[0].tagName, "summary");
  assert.equal(details.children[0].textContent, "Lessons");
  const sections = details.querySelectorAll(".side-topic");
  assert.equal(sections.length, 2);
  assert.equal(sections[0].children[0].textContent, "First");
  const rows = details.querySelectorAll(".side-lesson");
  assert.equal(rows.length, 3);
  assert.equal(rows[0].className, "side-lesson lesson-completed");
  assert.equal(rows[1].className, "side-lesson lesson-visited");
  assert.equal(rows[2].className, "side-lesson lesson-not-started");
  const links = rows.map((row) => row.children[0]);
  assert.deepEqual(links.map((link) => link.href), ["/lesson/side.a", "/lesson/side.b", "/lesson/side.c"]);
  assert.deepEqual(links.map((link) => link.getAttribute("aria-current")), [null, "page", null]);
});

test("refresh redraws lesson states without duplicating the topic sections", async () => {
  progress.clearLesson("side.a");
  progress.clearLesson("side.b");
  progress.markVisited("side.a");
  const { aside, refresh } = await mountSidebarHarness({ activeId: "side.a" });
  const details = aside.children[0];
  assert.equal(details.querySelectorAll(".side-topic").length, 2);
  progress.markCompleted("side.a");
  await withDom({ "#sidebar": aside }, () => refresh());
  assert.equal(details.querySelectorAll(".side-topic").length, 2, "sections are replaced, not appended");
  const first = details.querySelectorAll(".side-lesson")[0];
  assert.equal(first.className, "side-lesson lesson-completed");
});

test("the sidebar is a closed disclosure on narrow screens and opens on a media change", async () => {
  const { aside, media } = await mountSidebarHarness({ wide: false, activeId: "side.a" });
  const details = aside.children[0];
  assert.equal(details.open, false);
  assert.equal(media.listeners.length, 1);
  assert.equal(media.listeners[0].event, "change");
  media.matches = true;
  media.listeners[0].fn();
  assert.equal(details.open, true);
});

test("a lesson-load failure shows an alert in the sidebar while keeping the summary", async () => {
  const { aside } = await mountSidebarHarness({ fail: true });
  const details = aside.children[0];
  const alert = details.querySelector(".error");
  assert.ok(alert, "an error paragraph is added");
  assert.equal(alert.getAttribute("role"), "alert");
  assert.match(alert.textContent, /^Lessons could not load\. /);
  assert.equal(details.querySelectorAll(".side-topic").length, 0);
});

test("mountSidebar returns a safe no-op when #sidebar is absent", async () => {
  await withDom({}, () => {
    const refresh = mountSidebar(sidebarCourse, null);
    assert.equal(typeof refresh, "function");
    assert.doesNotThrow(() => refresh());
  });
});
