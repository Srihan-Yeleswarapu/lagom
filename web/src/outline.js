// The course outline (/). It lists every lesson in order, grouped by topic,
// with each lesson's state. It also exports and imports local progress, so a
// learner can move it to another browser.
import { loadCourse, loadAllLessons, lessonHref, flattenOutline } from "./content.js";
import { h } from "./dom.js";
import { progress } from "./runtime.js";
import { lessonFlags } from "./status.js";
import { STATUS_LABELS, statusOf } from "./progress.js";
import { mountSidebar, mountTopicBar, progressNote, showLoadError } from "./chrome.js";
import { mountSearch } from "./search.js";

const main = document.querySelector("main");

async function start() {
  try {
    const course = await loadCourse();
    const refreshSidebar = mountSidebar(course, null);
    mountTopicBar(course, null);
    const lessons = await loadAllLessons(course);
    render(course, lessons, refreshSidebar);
  } catch (error) {
    showLoadError(main, error);
  }
}

// The dark banner at the top of the course, with the three ways in: the first
// lesson, the free playground, and the reference.
function hero(course, firstLessonId) {
  return h(
    "section",
    { className: "hero" },
    h("p", { className: "hero-kicker" }, "Simple syntax, not a simple language"),
    h("h1", {}, course.title),
    h(
      "p",
      { className: "hero-lead" },
      "Learn Lagom one short idea at a time. Every lesson has a playground that runs in your browser, and your progress stays on this computer.",
    ),
    h(
      "div",
      { className: "hero-actions" },
      h("a", { className: "hero-button", href: lessonHref(firstLessonId) }, "Start learning"),
      h("a", { className: "hero-button ghost", href: "/practice" }, "Open the playground"),
      h("a", { className: "hero-button ghost", href: "/reference" }, "Browse the reference"),
    ),
  );
}

// What phase M3 added. The cards link straight into the new topics.
function newInM3() {
  const card = (href, title, text) =>
    h("a", { className: "m3-card", href }, h("h3", {}, title), h("p", {}, text));
  return h(
    "section",
    { className: "m3-strip", "aria-labelledby": "m3-heading" },
    h("h2", { id: "m3-heading" }, "New in phase M3: reach"),
    h(
      "p",
      {},
      "Lagom now reaches outside itself: into C libraries, into memory it owns by hand, and into the tools a real project needs.",
    ),
    h(
      "div",
      { className: "m3-cards" },
      card(
        lessonHref("interop.libraries"),
        "Reaching into C",
        "Declare C functions, generate bindings from a header, and gate every call with unsafe because.",
      ),
      card(
        lessonHref("expert.owning"),
        "Expert-level control",
        "Owning regions, shared fields guarded by a lock, and values computed at compile time.",
      ),
      card(
        lessonHref("tools.property"),
        "Tools for real programs",
        "Property tests, fuzzing, the debugger, the profiler, packages and cross-compilation.",
      ),
    ),
  );
}

function render(course, lessons, refreshSidebar) {
  const list = h("div", { className: "topics" });
  const importStatus = h("p", { className: "meta", role: "status" });

  const order = flattenOutline(course);
  const total = order.length;
  const meterFill = h("span", { className: "progress-fill" });
  const meter = h(
    "div",
    {
      className: "progress-meter",
      role: "progressbar",
      "aria-valuemin": "0",
      "aria-valuemax": String(total),
      "aria-label": "Lessons completed",
    },
    meterFill,
  );
  const meterText = h("p", { className: "meta" });

  function renderList() {
    list.replaceChildren(...course.topics.map((topic) => topicSection(topic, lessons)));
    const done = order.filter(({ id }) => statusOf(lessonFlags(progress, lessons[id])) === "completed").length;
    meterFill.style.width = `${total ? Math.round((done / total) * 100) : 0}%`;
    meter.setAttribute("aria-valuenow", String(done));
    meterText.textContent = `${done} of ${total} lessons completed.`;
  }

  function exportProgress() {
    const url = URL.createObjectURL(new Blob([progress.exportJson()], { type: "application/json" }));
    const link = h("a", { href: url, download: "lagom-progress.json" });
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function importFile(event) {
    const input = event.target;
    const file = input.files?.[0];
    if (!file) return;
    try {
      const counts = progress.importJson(await file.text());
      importStatus.textContent = `Imported progress for ${counts.lessons} lessons and ${counts.drafts} saved drafts. Progress already in this browser is kept.`;
      renderList();
      refreshSidebar();
    } catch (error) {
      importStatus.textContent = `Could not import that file. ${error.message}`;
    }
    input.value = "";
  }

  const fileInput = h("input", {
    type: "file",
    accept: "application/json,.json",
    className: "sr-only",
    id: "import-file",
    "aria-label": "Progress file to import",
    onchange: importFile,
  });

  document.title = `${course.title}`;
  main.replaceChildren(
    hero(course, order[0].id),
    newInM3(),
    list,
    h(
      "section",
      { className: "progress-tools", "aria-labelledby": "progress-heading" },
      h("h2", { id: "progress-heading" }, "Your progress"),
      meter,
      meterText,
      progressNote(progress),
      h(
        "div",
        { className: "row" },
        h("button", { type: "button", onclick: exportProgress }, "Export progress"),
        h("label", { className: "button-like", htmlFor: "import-file" }, "Import progress…"),
        fileInput,
      ),
      importStatus,
    ),
    h("p", { className: "practice-link" }, h("a", { href: "/practice" }, "Open the practice playground")),
  );
  renderList();
}

function topicSection(topic, lessons) {
  return h(
    "section",
    { className: "topic", id: topic.id },
    h("h2", {}, topic.title),
    h(
      "ol",
      { className: "lessons" },
      topic.lessons.map((id) => lessonItem(lessons[id])),
    ),
  );
}

function lessonItem(lesson) {
  const state = statusOf(lessonFlags(progress, lesson));
  return h(
    "li",
    { className: `lesson lesson-${state}` },
    h("a", { href: lessonHref(lesson.id), className: "lesson-title" }, lesson.title),
    h("p", { className: "objective" }, lesson.objective),
    h(
      "p",
      { className: "meta" },
      `About ${lesson.minutes} min · `,
      h("span", { className: "state" }, STATUS_LABELS[state]),
    ),
  );
}

mountSearch();
start();
