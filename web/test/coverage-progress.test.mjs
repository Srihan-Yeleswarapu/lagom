import { test } from "node:test";
import assert from "node:assert/strict";
import {
  DRAFTS_KEY,
  PROGRESS_KEY,
  STATUS_LABELS,
  createProgressStore,
  statusOf,
} from "../src/progress.js";

const NONE = { visited: false, attempted: false, completed: false };

class MemoryStorage {
  constructor() {
    this.map = new Map();
    this.writes = 0;
  }
  getItem(key) {
    return this.map.has(key) ? this.map.get(key) : null;
  }
  setItem(key, value) {
    this.writes += 1;
    this.map.set(key, String(value));
  }
  removeItem(key) {
    this.map.delete(key);
  }
}

test("the exported storage keys are stable", () => {
  assert.equal(PROGRESS_KEY, "lagom.progress.v1");
  assert.equal(DRAFTS_KEY, "lagom.drafts.v1");
});

test("STATUS_LABELS names every status and statusOf picks the highest state", () => {
  assert.deepEqual(STATUS_LABELS, {
    "not-started": "Not started",
    visited: "Visited",
    attempted: "Attempted",
    completed: "Completed",
  });
  assert.equal(statusOf(undefined), "not-started");
  assert.equal(statusOf({}), "not-started");
  assert.equal(statusOf({ visited: true }), "visited");
  assert.equal(statusOf({ visited: true, attempted: true }), "attempted");
  assert.equal(statusOf({ visited: true, attempted: true, completed: true }), "completed");
  assert.equal(statusOf({ visited: true, completed: true }), "completed");
  assert.equal(statusOf({ attempted: true, completed: true }), "completed");
  // Higher flags alone still win.
  assert.equal(statusOf({ attempted: true }), "attempted");
  assert.equal(statusOf({ completed: true }), "completed");
});

test("get returns a fresh copy so callers cannot mutate stored progress", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markVisited("a");
  const flags = store.get("a");
  flags.visited = false;
  flags.completed = true;
  assert.deepEqual(store.get("a"), { visited: true, attempted: false, completed: false });
});

test("all three flags combine without overwriting each other", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markCompleted("a");
  store.markVisited("a");
  store.markAttempted("a");
  assert.deepEqual(store.get("a"), { visited: true, attempted: true, completed: true });
});

test("setting a flag that is already true returns early without another write", () => {
  const storage = new MemoryStorage();
  const store = createProgressStore(storage);
  store.markVisited("a");
  assert.equal(storage.writes, 1);
  store.markVisited("a");
  assert.equal(storage.writes, 1, "re-marking the same flag is a no-op");
  store.markAttempted("a");
  assert.equal(storage.writes, 2);
  store.markAttempted("a");
  assert.equal(storage.writes, 2);
  store.markCompleted("a");
  store.markCompleted("a");
  assert.equal(storage.writes, 3);
});

test("separate lessons keep separate flags", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markVisited("a");
  store.markAttempted("b");
  store.markCompleted("c");
  assert.deepEqual(store.get("a"), { visited: true, attempted: false, completed: false });
  assert.deepEqual(store.get("b"), { visited: false, attempted: true, completed: false });
  assert.deepEqual(store.get("c"), { visited: false, attempted: false, completed: true });
  assert.deepEqual(store.get("missing"), NONE);
});

test("clearLesson on an unknown lesson leaves existing progress unchanged", () => {
  const storage = new MemoryStorage();
  const store = createProgressStore(storage);
  store.markVisited("a");
  const writes = storage.writes;
  store.clearLesson("unknown");
  assert.equal(store.get("a").visited, true);
  assert.equal(storage.writes, writes + 1, "clear writes the unchanged map once");
});

test("clearLesson leaves drafts and other lessons untouched", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markVisited("a");
  store.markCompleted("b");
  store.saveDraft("a", "draft a");
  store.clearLesson("a");
  assert.deepEqual(store.get("a"), NONE);
  assert.equal(store.get("b").completed, true);
  assert.equal(store.getDraft("a"), "draft a");
});

test("drafts are strings keyed by playground id; a non-string draft reads as null", () => {
  const storage = new MemoryStorage();
  const store = createProgressStore(storage);
  store.saveDraft("p", "say 1");
  store.saveDraft("p", "say 2");
  assert.equal(store.getDraft("p"), "say 2");
  storage.setItem(DRAFTS_KEY, JSON.stringify({ p: 42, q: "ok" }));
  assert.equal(store.getDraft("p"), null);
  assert.equal(store.getDraft("q"), "ok");
});

test("removeDraft on an unknown id still writes and keeps the other drafts", () => {
  const store = createProgressStore(new MemoryStorage());
  store.saveDraft("keep", "k");
  store.removeDraft("absent");
  assert.equal(store.getDraft("keep"), "k");
  assert.equal(store.getDraft("absent"), null);
});

test("corrupt or non-object stored JSON reads as empty", () => {
  for (const bad of ["{not json", "null", "42", '"text"', "true"]) {
    const storage = new MemoryStorage();
    storage.setItem(PROGRESS_KEY, bad);
    storage.setItem(DRAFTS_KEY, bad);
    const store = createProgressStore(storage);
    assert.deepEqual(store.get("a"), NONE, bad);
    assert.equal(store.getDraft("p"), null, bad);
  }
});

test("a storage whose getItem throws reads as empty and its writes report non-persistent", () => {
  const storage = {
    getItem() {
      throw new Error("blocked");
    },
    setItem() {
      throw new Error("blocked");
    },
    removeItem() {
      throw new Error("blocked");
    },
  };
  const store = createProgressStore(storage);
  assert.deepEqual(store.get("a"), NONE);
  assert.equal(store.getDraft("p"), null);
  assert.doesNotThrow(() => store.markVisited("a"));
  assert.doesNotThrow(() => store.saveDraft("p", "x"));
  assert.doesNotThrow(() => store.clearLesson("a"));
  assert.equal(store.persistent, false);
  const exported = JSON.parse(store.exportJson());
  assert.deepEqual(exported.lessons, {});
  assert.deepEqual(exported.drafts, {});
});

test("a failing setItem only flips persistent to false; reads keep working", () => {
  const storage = new MemoryStorage();
  const store = createProgressStore(storage);
  store.markVisited("a");
  assert.equal(store.persistent, true);
  const realSet = storage.setItem.bind(storage);
  let fail = false;
  storage.setItem = (key, value) => {
    if (fail) throw new Error("quota");
    realSet(key, value);
  };
  fail = true;
  assert.doesNotThrow(() => store.markVisited("b"));
  assert.equal(store.persistent, false);
  assert.equal(store.get("a").visited, true);
  assert.equal(store.get("b").visited, false);
});

test("exportJson has the documented format, version, lessons, and drafts", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markCompleted("a");
  store.saveDraft("p", "say 1");
  const text = store.exportJson();
  assert.match(text, /\n  "format": "lagom-progress",/);
  const doc = JSON.parse(text);
  assert.deepEqual(doc, {
    format: "lagom-progress",
    version: 1,
    lessons: { a: { visited: false, attempted: false, completed: true } },
    drafts: { p: "say 1" },
  });
});

test("export then import round-trips into a fresh store", () => {
  const source = createProgressStore(new MemoryStorage());
  source.markVisited("a");
  source.markCompleted("a");
  source.saveDraft("p", "say 1");
  const target = createProgressStore(new MemoryStorage());
  const counts = target.importJson(source.exportJson());
  assert.deepEqual(counts, { lessons: 1, drafts: 1 });
  assert.deepEqual(target.get("a"), { visited: true, attempted: false, completed: true });
  assert.equal(target.getDraft("p"), "say 1");
});

test("importing flags is a strict OR and normalizes the three known flags", () => {
  const store = createProgressStore(new MemoryStorage());
  store.markVisited("a");
  store.markAttempted("b");
  const incoming = JSON.stringify({
    format: "lagom-progress",
    version: 1,
    lessons: {
      // existing visited survives; incoming attempted/completed are added.
      a: { visited: false, attempted: true, completed: true, extra: 9 },
      // existing attempted survives; incoming false flags do not remove it.
      b: { visited: false, attempted: false, completed: false },
      // non-boolean truthy values are not treated as true.
      c: { visited: "yes", attempted: 1, completed: null },
    },
    drafts: {},
  });
  const counts = store.importJson(incoming);
  assert.equal(counts.lessons, 3, "every object entry counts");
  assert.deepEqual(store.get("a"), { visited: true, attempted: true, completed: true });
  assert.deepEqual(store.get("b"), { visited: false, attempted: true, completed: false });
  assert.deepEqual(store.get("c"), NONE, "only literal true sets a flag");
});

test("import skips malformed lesson entries but still counts valid ones", () => {
  const store = createProgressStore(new MemoryStorage());
  const counts = store.importJson(
    JSON.stringify({
      format: "lagom-progress",
      version: 1,
      lessons: {
        good: { completed: true },
        number: 5,
        text: "yes",
        nothing: null,
      },
      drafts: {},
    }),
  );
  assert.equal(counts.lessons, 1);
  assert.equal(store.get("good").completed, true);
  assert.deepEqual(store.get("number"), NONE);
});

test("import keeps an existing draft even when it is an empty string", () => {
  const store = createProgressStore(new MemoryStorage());
  store.saveDraft("empty", "");
  store.saveDraft("taken", "mine");
  const counts = store.importJson(
    JSON.stringify({
      format: "lagom-progress",
      version: 1,
      lessons: {},
      drafts: {
        empty: "incoming",
        taken: "theirs",
        fresh: "new",
        bad: 7,
        missing: null,
      },
    }),
  );
  assert.equal(counts.drafts, 1);
  assert.equal(store.getDraft("empty"), "");
  assert.equal(store.getDraft("taken"), "mine");
  assert.equal(store.getDraft("fresh"), "new");
  assert.equal(store.getDraft("bad"), null);
});

test("importing the same export twice counts lessons again but not drafts", () => {
  const source = createProgressStore(new MemoryStorage());
  source.markCompleted("a");
  source.saveDraft("p", "d");
  const exported = source.exportJson();
  const target = createProgressStore(new MemoryStorage());
  assert.deepEqual(target.importJson(exported), { lessons: 1, drafts: 1 });
  assert.deepEqual(target.importJson(exported), { lessons: 1, drafts: 0 });
  assert.equal(target.get("a").completed, true);
  assert.equal(target.getDraft("p"), "d");
});

test("import accepts missing lessons or drafts objects and reports zero counts", () => {
  const store = createProgressStore(new MemoryStorage());
  assert.deepEqual(
    store.importJson(JSON.stringify({ format: "lagom-progress", version: 1 })),
    { lessons: 0, drafts: 0 },
  );
  assert.deepEqual(
    store.importJson(
      JSON.stringify({ format: "lagom-progress", version: 1, lessons: null, drafts: null }),
    ),
    { lessons: 0, drafts: 0 },
  );
});

test("import rejects malformed documents with clear errors", () => {
  const store = createProgressStore(new MemoryStorage());
  for (const bad of [
    "null",
    "[]",
    "{}",
    '{"format":"other","version":1}',
    '{"format":"lagom-progress","version":2}',
    '{"format":"lagom-progress","version":"1"}',
  ]) {
    assert.throws(() => store.importJson(bad), /not a Lagom progress export/, bad);
  }
  assert.throws(() => store.importJson("{bad"), SyntaxError);
});

test("two stores on one storage see each other's updates", () => {
  const storage = new MemoryStorage();
  const one = createProgressStore(storage);
  const two = createProgressStore(storage);
  one.markAttempted("a");
  assert.equal(two.get("a").attempted, true);
  two.saveDraft("p", "from two");
  assert.equal(one.getDraft("p"), "from two");
});

test("a storage that returns undefined for missing keys falls back to empty", () => {
  const store = createProgressStore({
    getItem() {
      return undefined;
    },
    setItem() {},
    removeItem() {},
  });
  assert.deepEqual(store.get("a"), NONE);
  assert.equal(store.getDraft("p"), null);
});
