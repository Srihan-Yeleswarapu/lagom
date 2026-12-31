// Small DOM pieces shared by the outline, lesson, and practice pages.
import { h } from "./dom.js";
import { loadAllLessons, lessonHref } from "./content.js";
import { lessonFlags } from "./status.js";
import { statusOf } from "./progress.js";
import { progress } from "./runtime.js";

export function progressNote(progress) {
  return h(
    "p",
    { className: "note" },
    "Your progress and saved code are kept only in this browser. Clearing site data or using a private window can lose them. Use Export progress on the course outline to keep a copy.",
    progress.persistent
      ? null
      : h("strong", {}, " This browser is not saving data, so progress will not survive a reload."),
  );
}

export function showLoadError(container, error) {
  container.replaceChildren(
    h("p", { className: "error", role: "alert" }, `This page could not load. ${error.message}`),
  );
}

// topic tabs under the header; active topic gets aria-current
export function mountTopicBar(course, activeTopicId) {
  const bar = document.querySelector("#topic-bar");
  if (!bar) return;
  bar.replaceChildren(
    h(
      "ul",
      { className: "topic-tabs" },
      course.topics.map((topic) =>
        h(
          "li",
          {},
          h(
            "a",
            {
              href: lessonHref(topic.lessons[0]),
              className: "topic-tab",
              "aria-current": topic.id === activeTopicId ? "page" : null,
            },
            topic.title,
          ),
        ),
      ),
    ),
  );
}

// sidebar lesson list with each lesson's state
function sidebarTopics(course, lessons, activeId) {
  return course.topics.map((topic) =>
    h(
      "section",
      { className: "side-topic" },
      h("h2", {}, topic.title),
      h(
        "ol",
        { className: "side-lessons" },
        topic.lessons.map((id) => {
          const lesson = lessons[id];
          const state = statusOf(lessonFlags(progress, lesson));
          return h(
            "li",
            { className: `side-lesson lesson-${state}` },
            h(
              "a",
              {
                href: lessonHref(id),
                className: "side-link",
                "aria-current": id === activeId ? "page" : null,
              },
              lesson.title,
            ),
          );
        }),
      ),
    ),
  );
}

// full page loads reset the sidebar scroll, so place the previous lesson at the top.
// runs once after load; later refreshes leave the scroll alone.
function scrollToActive(aside, details) {
  if (!details.open) return;
  const current = details.querySelector('.side-link[aria-current="page"]');
  if (!current) return;
  const rows = Array.from(details.querySelectorAll(".side-lesson"));
  const index = rows.findIndex((row) => row.contains(current));
  if (index < 0) return;
  // element position in the sidebar's scroll space
  const topOf = (element) =>
    element.getBoundingClientRect().top - aside.getBoundingClientRect().top + aside.scrollTop;
  const hasPrevious = index > 0;
  const anchor = hasPrevious ? rows[index - 1] : rows[index];
  const gap = hasPrevious ? 8 : 16;
  aside.scrollTop = Math.max(0, topOf(anchor) - gap);
}

// fills the sidebar, returns refresh(); narrow screens start collapsed
export function mountSidebar(course, activeId) {
  const aside = document.querySelector("#sidebar");
  if (!aside) return () => {};
  const wide = window.matchMedia("(min-width: 900px)");
  let lessons = null;
  const details = h("details", { className: "side-details" });
  const summary = h("summary", { className: "side-summary" }, "Lessons");
  details.append(summary);

  const fill = () => {
    details.querySelectorAll(".side-topic").forEach((node) => node.remove());
    if (lessons) details.append(...sidebarTopics(course, lessons, activeId));
  };
  const syncOpen = () => {
    details.open = wide.matches;
  };

  aside.replaceChildren(details);
  syncOpen();
  wide.addEventListener("change", syncOpen);

  loadAllLessons(course).then(
    (loaded) => {
      lessons = loaded;
      fill();
      scrollToActive(aside, details);
    },
    (error) => {
      details.append(h("p", { className: "error", role: "alert" }, `Lessons could not load. ${error.message}`));
    },
  );
  return fill;
}
