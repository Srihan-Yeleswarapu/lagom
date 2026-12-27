import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  flattenOutline,
  lessonHref,
  loadAllLessons,
  loadCourse,
  loadLesson,
  neighbours,
} from "../src/content.js";
import { createProgressStore } from "../src/progress.js";
import {
  examplePlaygroundId,
  exercisesOf,
  lessonFlags,
  resetLessonProgress,
} from "../src/status.js";
import { searchLessons } from "../src/search.js";
import { buildTranscript, transcriptText } from "../src/transcript.js";

const here = dirname(fileURLToPath(import.meta.url));
const contentDir = join(here, "..", "content");
const course = JSON.parse(readFileSync(join(contentDir, "course.json"), "utf8"));
const reference = JSON.parse(readFileSync(join(contentDir, "reference.json"), "utf8"));
const lessonDir = join(contentDir, "lessons");
const lessons = Object.fromEntries(
  readdirSync(lessonDir)
    .filter((file) => file.endsWith(".json"))
    .map((file) => [file.slice(0, -".json".length), JSON.parse(readFileSync(join(lessonDir, file), "utf8"))]),
);

class MemoryStorage {
  constructor() {
    this.map = new Map();
  }
  getItem(key) {
    return this.map.has(key) ? this.map.get(key) : null;
  }
  setItem(key, value) {
    this.map.set(key, String(value));
  }
  removeItem(key) {
    this.map.delete(key);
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

// ---------------------------------------------------------------------------
// content.js: pure outline helpers
// ---------------------------------------------------------------------------

const outlineCourse = {
  title: "Course",
  topics: [
    { id: "t1", title: "First Topic", lessons: ["a", "b"] },
    { id: "t2", title: "Second Topic", lessons: ["c"] },
    { id: "t3", title: "Empty Topic", lessons: [] },
  ],
};

test("flattenOutline keeps topic order and lesson order with topic metadata", () => {
  assert.deepEqual(flattenOutline(outlineCourse), [
    { id: "a", topicId: "t1", topicTitle: "First Topic" },
    { id: "b", topicId: "t1", topicTitle: "First Topic" },
    { id: "c", topicId: "t2", topicTitle: "Second Topic" },
  ]);
});

test("flattenOutline of a course with no topics is empty", () => {
  assert.deepEqual(flattenOutline({ title: "Empty", topics: [] }), []);
});

test("neighbours returns the surrounding lessons or null at the edges", () => {
  assert.deepEqual(neighbours(outlineCourse, "a"), { prev: null, next: "b" });
  assert.deepEqual(neighbours(outlineCourse, "b"), { prev: "a", next: "c" });
  assert.deepEqual(neighbours(outlineCourse, "c"), { prev: "b", next: null });
  assert.equal(neighbours(outlineCourse, "nope"), null);
  const single = { title: "S", topics: [{ id: "t", title: "T", lessons: ["only"] }] };
  assert.deepEqual(neighbours(single, "only"), { prev: null, next: null });
  assert.equal(neighbours({ title: "E", topics: [] }, "x"), null);
});

test("lessonHref encodes ids safely into a path", () => {
  assert.equal(lessonHref("basics.print"), "/lesson/basics.print");
  assert.equal(lessonHref("a/b c"), "/lesson/a%2Fb%20c");
  assert.equal(lessonHref("héllo"), "/lesson/h%C3%A9llo");
  assert.equal(lessonHref(""), "/lesson/");
});

// ---------------------------------------------------------------------------
// content.js: fetch loaders
// ---------------------------------------------------------------------------

test("loadCourse and loadLesson fetch the right absolute URLs and return parsed JSON", async () => {
  const requested = [];
  const fetchMock = async (url) => {
    requested.push(url);
    return {
      ok: true,
      status: 200,
      async json() {
        return { url };
      },
    };
  };
  await withGlobal("fetch", fetchMock, async () => {
    assert.deepEqual(await loadCourse(), { url: "/content/course.json" });
    assert.deepEqual(await loadLesson("a b/c"), { url: "/content/lessons/a%20b%2Fc.json" });
    assert.deepEqual(await loadLesson("basics.print"), { url: "/content/lessons/basics.print.json" });
  });
  assert.deepEqual(requested, [
    "/content/course.json",
    "/content/lessons/a%20b%2Fc.json",
    "/content/lessons/basics.print.json",
  ]);
});

test("a failed response throws a message naming the URL and status", async () => {
  await withGlobal(
    "fetch",
    async (url) => ({ ok: false, status: url.endsWith("course.json") ? 404 : 500 }),
    async () => {
      await assert.rejects(loadCourse(), {
        message: "Could not load /content/course.json (404).",
      });
      await assert.rejects(loadLesson("x"), {
        message: "Could not load /content/lessons/x.json (500).",
      });
    },
  );
});

test("loadAllLessons fetches every outlined lesson once and keys the lessons by id", async () => {
  const requested = [];
  await withGlobal(
    "fetch",
    async (url) => {
      requested.push(url);
      const id = url.match(/lessons\/(.*)\.json$/)?.[1];
      return { ok: true, status: 200, async json() { return { id }; } };
    },
    async () => {
      const all = await loadAllLessons(outlineCourse);
      assert.deepEqual(all, { a: { id: "a" }, b: { id: "b" }, c: { id: "c" } });
    },
  );
  assert.deepEqual(requested, [
    "/content/lessons/a.json",
    "/content/lessons/b.json",
    "/content/lessons/c.json",
  ]);
});

test("loadAllLessons propagates a lesson load failure", async () => {
  await withGlobal(
    "fetch",
    async (url) => {
      if (url.endsWith("b.json")) return { ok: false, status: 500 };
      return { ok: true, status: 200, async json() { return {}; } };
    },
    async () => {
      await assert.rejects(loadAllLessons(outlineCourse), {
        message: "Could not load /content/lessons/b.json (500).",
      });
    },
  );
});

// ---------------------------------------------------------------------------
// Shipped content invariants
// ---------------------------------------------------------------------------

const allBlocks = (type) =>
  Object.entries(lessons).flatMap(([id, lesson]) =>
    lesson.body.filter((block) => block.type === type).map((block) => ({ lessonId: id, block })),
  );

test("the shipped course has topics with unique ids, titles, and non-empty lesson lists", () => {
  assert.ok(typeof course.title === "string" && course.title.length > 0);
  assert.ok(Array.isArray(course.topics) && course.topics.length > 0);
  const ids = course.topics.map((topic) => topic.id);
  assert.equal(new Set(ids).size, ids.length, "duplicate topic id");
  for (const topic of course.topics) {
    assert.ok(typeof topic.id === "string" && topic.id.length > 0, "topic id");
    assert.ok(typeof topic.title === "string" && topic.title.length > 0, `${topic.id}: title`);
    assert.ok(Array.isArray(topic.lessons) && topic.lessons.length > 0, `${topic.id}: lessons`);
  }
});

test("every shipped lesson has exactly the expected fields with non-empty values", () => {
  assert.ok(Object.keys(lessons).length > 0);
  for (const [id, lesson] of Object.entries(lessons)) {
    assert.deepEqual(
      Object.keys(lesson).sort(),
      ["body", "id", "minutes", "objective", "title"],
      `${id}: top-level fields`,
    );
    assert.equal(lesson.id, id);
    assert.ok(typeof lesson.title === "string" && lesson.title.length > 0, `${id}: title`);
    assert.ok(typeof lesson.objective === "string" && lesson.objective.length > 0, `${id}: objective`);
    assert.ok(Number.isInteger(lesson.minutes) && lesson.minutes > 0, `${id}: minutes`);
    assert.ok(Array.isArray(lesson.body) && lesson.body.length > 0, `${id}: body`);
  }
});

test("every shipped lesson block has the fields its type needs", () => {
  for (const [id, lesson] of Object.entries(lessons)) {
    for (const block of lesson.body) {
      assert.ok(
        ["p", "list", "note", "code", "example", "exercise"].includes(block.type),
        `${id}: unknown block type ${block.type}`,
      );
      if (block.type === "p") {
        assert.ok(typeof block.text === "string" && block.text.length > 0, `${id}: p.text`);
      } else if (block.type === "list") {
        assert.ok(Array.isArray(block.items) && block.items.length > 0, `${id}: list.items`);
        for (const item of block.items) {
          assert.ok(typeof item === "string" && item.length > 0, `${id}: list item`);
        }
      } else if (block.type === "note") {
        assert.ok(typeof block.text === "string" && block.text.length > 0, `${id}: note.text`);
      } else if (block.type === "code") {
        assert.ok(typeof block.code === "string" && block.code.length > 0, `${id}: code.code`);
        assert.ok(
          block.language === undefined || ["lagom", "sh", "text"].includes(block.language),
          `${id}: code.language ${block.language}`,
        );
        assert.ok(block.title === undefined || typeof block.title === "string", `${id}: code.title`);
      } else if (block.type === "example") {
        assert.ok(typeof block.title === "string" && block.title.length > 0, `${id}: example.title`);
        assert.ok(
          typeof block.code === "string" && block.code.length > 0 && block.code.endsWith("\n"),
          `${id}: example.code ends with a newline`,
        );
        assert.ok(Array.isArray(block.expected), `${id}: example.expected`);
        assert.ok(
          block.expected.every((line) => typeof line === "string"),
          `${id}: example.expected lines are strings`,
        );
        assert.ok(["none", "ask"].includes(block.inputMode), `${id}: example.inputMode`);
        if (block.stdin !== undefined) {
          assert.ok(
            Array.isArray(block.stdin) && block.stdin.every((line) => typeof line === "string"),
            `${id}: example.stdin lines are strings`,
          );
        }
      } else if (block.type === "exercise") {
        assert.ok(typeof block.id === "string" && block.id.length > 0, `${id}: exercise.id`);
        assert.ok(typeof block.prompt === "string" && block.prompt.length > 0, `${block.id}: prompt`);
        assert.ok(typeof block.starter === "string" && block.starter.length > 0, `${block.id}: starter`);
        assert.ok(typeof block.solution === "string" && block.solution.length > 0, `${block.id}: solution`);
        assert.ok(block.starter !== block.solution, `${block.id}: starter is not the solution`);
        assert.ok(["check", "run", "both"].includes(block.runMode), `${block.id}: runMode`);
        assert.ok(["none", "ask"].includes(block.inputMode), `${block.id}: inputMode`);
        assert.ok(block.title === undefined || typeof block.title === "string", `${block.id}: title`);
        assert.ok(Array.isArray(block.checks) && block.checks.length > 0, `${block.id}: checks`);
      }
    }
  }
});

test("every exercise check has a unique id, known kind, and valid definition", () => {
  const exerciseIds = allBlocks("exercise").map(({ block }) => block.id);
  assert.equal(new Set(exerciseIds).size, exerciseIds.length, "duplicate exercise id");

  for (const { block } of allBlocks("exercise")) {
    const checkIds = block.checks.map((check) => check.id);
    assert.equal(new Set(checkIds).size, checkIds.length, `${block.id}: duplicate check id`);
    for (const check of block.checks) {
      assert.ok(typeof check.id === "string" && check.id.length > 0, `${block.id}: check id`);
      assert.ok(
        typeof check.description === "string" && check.description.length > 0,
        `${block.id}/${check.id}: description`,
      );
      assert.ok(
        ["compiles", "output", "source"].includes(check.kind),
        `${block.id}/${check.id}: kind ${check.kind}`,
      );
      if (check.kind === "output") {
        assert.ok(Array.isArray(check.expect), `${block.id}/${check.id}: expect array`);
        assert.ok(
          check.expect.every((line) => typeof line === "string"),
          `${block.id}/${check.id}: expect lines are strings`,
        );
        if (check.stdin !== undefined) {
          assert.ok(
            Array.isArray(check.stdin) && check.stdin.every((line) => typeof line === "string"),
            `${block.id}/${check.id}: stdin lines are strings`,
          );
        }
      }
      if (check.kind === "source") {
        assert.ok(typeof check.matches === "string" && check.matches.length > 0, `${block.id}/${check.id}: matches`);
        assert.ok(
          check.flags === undefined || typeof check.flags === "string",
          `${block.id}/${check.id}: flags`,
        );
        assert.doesNotThrow(
          () => new RegExp(check.matches, check.flags ?? "m"),
          `${block.id}/${check.id}: regex compiles`,
        );
      }
    }
  }
});

test("the shipped content has examples, exercises, and code blocks to test", () => {
  assert.ok(allBlocks("example").length > 0, "examples exist");
  assert.ok(allBlocks("exercise").length > 0, "exercises exist");
  assert.ok(allBlocks("code").length > 0, "read-only code blocks exist");
});

test("the reference has unique sections and well-formed two-column rows", () => {
  assert.ok(typeof reference.title === "string" && reference.title.length > 0);
  assert.ok(typeof reference.lead === "string" && reference.lead.length > 0);
  assert.ok(Array.isArray(reference.sections) && reference.sections.length > 0);
  const sectionIds = reference.sections.map((section) => section.id);
  assert.equal(new Set(sectionIds).size, sectionIds.length, "duplicate section id");
  for (const section of reference.sections) {
    assert.ok(typeof section.id === "string" && section.id.length > 0);
    assert.ok(typeof section.title === "string" && section.title.length > 0);
    assert.ok(section.intro === undefined || typeof section.intro === "string");
    assert.ok(Array.isArray(section.rows) && section.rows.length > 0, `${section.id}: rows`);
    for (const row of section.rows) {
      assert.equal(row.length, 2, `${section.id}: row has two columns`);
      assert.ok(row.every((cell) => typeof cell === "string" && cell.length > 0), `${section.id}: row cells`);
    }
  }
  assert.ok(Array.isArray(reference.commands) && reference.commands.length > 0);
  for (const row of reference.commands) {
    assert.equal(row.length, 2, "command row has two columns");
    assert.ok(row.every((cell) => typeof cell === "string" && cell.length > 0), "command cells");
  }
});

// ---------------------------------------------------------------------------
// status.js
// ---------------------------------------------------------------------------

test("exercisesOf returns only exercise blocks, in body order", () => {
  const ex1 = { type: "exercise", id: "e1" };
  const ex2 = { type: "exercise", id: "e2" };
  const lesson = {
    id: "l",
    body: [{ type: "p", text: "intro" }, ex1, { type: "example" }, { type: "note" }, ex2],
  };
  assert.deepEqual(exercisesOf(lesson), [ex1, ex2]);
  assert.equal(exercisesOf(lesson)[0], ex1, "returns the original block objects");
  assert.deepEqual(exercisesOf({ id: "r", body: [{ type: "p" }] }), []);
});

test("examplePlaygroundId is scoped by lesson id and body index", () => {
  assert.equal(examplePlaygroundId("basics.ask", 1), "basics.ask#example-1");
  assert.equal(examplePlaygroundId("", 0), "#example-0");
  assert.notEqual(examplePlaygroundId("a", 0), examplePlaygroundId("a", 1));
});

test("lessonFlags keeps visited and attempted from the lesson's own flags", () => {
  const progress = createProgressStore(new MemoryStorage());
  const lesson = { id: "r", body: [{ type: "p" }] };
  progress.markVisited("r");
  assert.deepEqual(lessonFlags(progress, lesson), { visited: true, attempted: false, completed: false });
  progress.markAttempted("r");
  assert.deepEqual(lessonFlags(progress, lesson), { visited: true, attempted: true, completed: false });
  progress.markCompleted("r");
  assert.deepEqual(lessonFlags(progress, lesson), { visited: true, attempted: true, completed: true });
});

test("a lesson with exercises is complete only when every exercise is complete", () => {
  const progress = createProgressStore(new MemoryStorage());
  const lesson = {
    id: "l",
    body: [
      { type: "exercise", id: "e1" },
      { type: "exercise", id: "e2" },
      { type: "exercise", id: "e3" },
    ],
  };
  assert.deepEqual(lessonFlags(progress, lesson), { visited: false, attempted: false, completed: false });
  progress.markCompleted("e1");
  progress.markCompleted("e2");
  assert.equal(lessonFlags(progress, lesson).completed, false);
  progress.markCompleted("e3");
  assert.equal(lessonFlags(progress, lesson).completed, true);
});

test("a lesson's own completed flag wins even when its exercises are not done", () => {
  const progress = createProgressStore(new MemoryStorage());
  const lesson = {
    id: "l",
    body: [
      { type: "exercise", id: "e1" },
      { type: "exercise", id: "e2" },
    ],
  };
  progress.markCompleted("l");
  assert.equal(lessonFlags(progress, lesson).completed, true);
});

test("resetLessonProgress clears the lesson flags, its exercises, and only its drafts", () => {
  const progress = createProgressStore(new MemoryStorage());
  const lesson = {
    id: "l",
    body: [
      { type: "p", text: "intro" }, // index 0
      { type: "example", code: "a" }, // index 1
      { type: "exercise", id: "e1" }, // index 2
      { type: "example", code: "b" }, // index 3
      { type: "exercise", id: "e2" }, // index 4
      { type: "note", text: "end" },
    ],
  };
  progress.markVisited("l");
  progress.markAttempted("l");
  progress.markCompleted("e1");
  progress.markCompleted("e2");
  progress.saveDraft("l#example-1", "draft ex1");
  progress.saveDraft("l#example-3", "draft ex2");
  progress.saveDraft("e1", "draft exercise 1");
  progress.saveDraft("e2", "draft exercise 2");
  progress.saveDraft("l#example-0", "not an example block");
  progress.markCompleted("other");
  progress.saveDraft("other", "keep me");

  resetLessonProgress(progress, lesson);

  assert.deepEqual(lessonFlags(progress, lesson), { visited: false, attempted: false, completed: false });
  assert.equal(progress.get("e1").completed, false);
  assert.equal(progress.get("e2").completed, false);
  assert.equal(progress.getDraft("l#example-1"), null);
  assert.equal(progress.getDraft("l#example-3"), null);
  assert.equal(progress.getDraft("e1"), null);
  assert.equal(progress.getDraft("e2"), null);
  assert.equal(progress.getDraft("l#example-0"), "not an example block");
  assert.equal(progress.get("other").completed, true);
  assert.equal(progress.getDraft("other"), "keep me");
});

// ---------------------------------------------------------------------------
// search.js
// ---------------------------------------------------------------------------

const searchCourse = {
  title: "Search Course",
  topics: [
    { id: "t1", title: "Topic Alpha", lessons: ["a", "b"] },
    { id: "t2", title: "Topic Beta", lessons: ["c", "missing"] },
  ],
};
const searchLessonsData = {
  a: { id: "a", title: "Apple", objective: "fruit" },
  b: { id: "b", title: "Banana", objective: "apple apple" },
  c: { id: "c", title: "Cherry", objective: "apple" },
};

test("search trims and lowercases the query, and blank queries find nothing", () => {
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, ""), []);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, " \t\n "), []);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "  APPLE\t"), [
    { id: "a", title: "Apple", topicTitle: "Topic Alpha", score: 2 },
    { id: "b", title: "Banana", topicTitle: "Topic Alpha", score: 1 },
    { id: "c", title: "Cherry", topicTitle: "Topic Beta", score: 1 },
  ]);
});

test("search scores a title word twice and an objective or topic word once", () => {
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "fruit"), [
    { id: "a", title: "Apple", topicTitle: "Topic Alpha", score: 1 },
  ]);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "topic"), [
    { id: "a", title: "Apple", topicTitle: "Topic Alpha", score: 1 },
    { id: "b", title: "Banana", topicTitle: "Topic Alpha", score: 1 },
    { id: "c", title: "Cherry", topicTitle: "Topic Beta", score: 1 },
  ]);
});

test("every query word must match, and words from different fields combine", () => {
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple fruit"), [
    { id: "a", title: "Apple", topicTitle: "Topic Alpha", score: 3 },
  ]);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple banana"), [
    // "banana" is in the title (2) and "apple" is in the objective (1).
    { id: "b", title: "Banana", topicTitle: "Topic Alpha", score: 3 },
  ]);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple zebra"), []);
});

test("a word can match both the title and the rest, so both points count", () => {
  // b has "apple" only in the objective, c too; a has it in its title.
  // "apple apple" doubles every match because duplicate words are scored separately.
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple apple"), [
    { id: "a", title: "Apple", topicTitle: "Topic Alpha", score: 4 },
    { id: "b", title: "Banana", topicTitle: "Topic Alpha", score: 2 },
    { id: "c", title: "Cherry", topicTitle: "Topic Beta", score: 2 },
  ]);
});

test("equal scores keep outline order and a missing lesson is skipped", () => {
  assert.deepEqual(
    searchLessons(searchCourse, searchLessonsData, "topic alpha").map((hit) => hit.id),
    ["a", "b"],
  );
  const onlyC = searchLessons(searchCourse, searchLessonsData, "beta");
  assert.deepEqual(onlyC.map((hit) => hit.id), ["c"]);
  // "missing" is in the outline but has no lesson object, so it never appears.
  assert.equal(searchLessons(searchCourse, searchLessonsData, "missing").length, 0);
});

test("the limit slices hits, including zero, and defaults to eight", () => {
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple", 0), []);
  assert.equal(searchLessons(searchCourse, searchLessonsData, "apple", 1).length, 1);
  assert.equal(searchLessons(searchCourse, searchLessonsData, "apple", 2).length, 2);

  const manyLessons = {};
  const topics = [];
  for (let t = 0; t < 3; t += 1) {
    const ids = [];
    for (let i = 0; i < 5; i += 1) {
      const id = `t${t}.l${i}`;
      ids.push(id);
      manyLessons[id] = { id, title: `Item ${id}`, objective: "match" };
    }
    topics.push({ id: `t${t}`, title: `Topic ${t}`, lessons: ids });
  }
  const many = { title: "Many", topics };
  assert.equal(searchLessons(many, manyLessons, "item").length, 8, "default cap");
  assert.equal(searchLessons(many, manyLessons, "item", 100).length, 15);
});

test("punctuation is matched literally and never treated as a pattern", () => {
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, "apple,"), []);
  assert.deepEqual(searchLessons(searchCourse, searchLessonsData, ".*"), []);
});

test("the real course search follows the same rules", () => {
  assert.deepEqual(searchLessons(course, lessons, ""), []);
  const hits = searchLessons(course, lessons, "functions", 50);
  assert.ok(hits.some((hit) => hit.id === "functions.define"));
  for (const hit of hits) {
    assert.equal(typeof hit.score, "number");
    assert.ok(hit.score >= 1);
    assert.equal(hit.title, lessons[hit.id].title);
    assert.ok(hit.topicTitle.length > 0);
  }
});

// ---------------------------------------------------------------------------
// transcript.js
// ---------------------------------------------------------------------------

test("an empty output with no asks is an empty transcript", () => {
  assert.deepEqual(buildTranscript([]), []);
  assert.deepEqual(buildTranscript([], []), []);
});

test("output without asks becomes say entries in order", () => {
  assert.deepEqual(buildTranscript(["one", "two"]), [
    { kind: "say", text: "one" },
    { kind: "say", text: "two" },
  ]);
});

test("a prompt already present is skipped once after its transcript matches", () => {
  const entries = buildTranscript(["What? ", "Hello!"], [
    { prompt: "What? ", transcript: "", answer: "Ada" },
  ]);
  assert.deepEqual(entries, [
    { kind: "prompt", text: "What? " },
    { kind: "answer", text: "Ada" },
    { kind: "say", text: "Hello!" },
  ]);
});

test("an ask whose transcript is not in the output keeps the output before its prompt", () => {
  const entries = buildTranscript(["x"], [
    { prompt: "Q? ", transcript: "missing", answer: "a" },
  ]);
  assert.deepEqual(entries, [
    { kind: "say", text: "x" },
    { kind: "prompt", text: "Q? " },
    { kind: "answer", text: "a" },
  ]);
});

test("if output at the transcript boundary is not the prompt, it is kept as output after the prompt", () => {
  const entries = buildTranscript(["before", "other"], [
    { prompt: "Q? ", transcript: "before", answer: "a" },
  ]);
  assert.deepEqual(entries, [
    { kind: "say", text: "before" },
    { kind: "prompt", text: "Q? " },
    { kind: "answer", text: "a" },
    { kind: "say", text: "other" },
  ]);
});

test("findPromptIndex searches from the current position, so repeated lines resolve in order", () => {
  const entries = buildTranscript(["a", "a", "b"], [
    { prompt: "a", transcript: "a", answer: "x" },
    { prompt: "a", transcript: "a\na", answer: "y" },
  ]);
  assert.deepEqual(entries, [
    { kind: "say", text: "a" },
    { kind: "prompt", text: "a" },
    { kind: "answer", text: "x" },
    { kind: "prompt", text: "a" },
    { kind: "answer", text: "y" },
    { kind: "say", text: "b" },
  ]);
});

test("a live waiting second ask is shown even before its prompt has output", () => {
  const entries = buildTranscript(["Q1? "], [
    { prompt: "Q1? ", transcript: "", answer: "a" },
    { prompt: "Q2? ", transcript: "Q1? \na", answer: undefined },
  ]);
  assert.deepEqual(entries, [
    { kind: "prompt", text: "Q1? " },
    { kind: "answer", text: "a" },
    { kind: "prompt", text: "Q2? " },
  ]);
});

test("an empty-string answer is an answer entry, while undefined adds nothing", () => {
  const withEmpty = buildTranscript(["Q? "], [{ prompt: "Q? ", transcript: "", answer: "" }]);
  assert.deepEqual(withEmpty, [
    { kind: "prompt", text: "Q? " },
    { kind: "answer", text: "" },
  ]);
  const waiting = buildTranscript(["Q? "], [{ prompt: "Q? ", transcript: "", answer: undefined }]);
  assert.deepEqual(waiting, [{ kind: "prompt", text: "Q? " }]);
});

test("null answer ends input with the documented note, and later output stays", () => {
  const entries = buildTranscript(["Q? ", "After"], [
    { prompt: "Q? ", transcript: "", answer: null },
  ]);
  assert.deepEqual(entries, [
    { kind: "prompt", text: "Q? " },
    { kind: "end", text: "No more input. The program needs another answer." },
    { kind: "say", text: "After" },
  ]);
});

test("transcriptText joins every entry text with one newline", () => {
  assert.equal(transcriptText([]), "");
  assert.equal(
    transcriptText([
      { kind: "prompt", text: "" },
      { kind: "answer", text: "" },
      { kind: "end", text: "end" },
      { kind: "say", text: "x" },
    ]),
    "\n\nend\nx",
  );
});
