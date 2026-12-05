// The reference page (/reference). Every reserved word, type and command in
// one place, read from content/reference.json. There is no playground here:
// this page is for looking things up while a lesson is open in another tab.
import { h } from "./dom.js";
import { loadCourse } from "./content.js";
import { mountTopicBar, showLoadError } from "./chrome.js";
import { mountSearch } from "./search.js";

const main = document.querySelector("main");

function table(headings, rows, wordColumn = true) {
  return h(
    "div",
    { className: "ref-table-wrap" },
    h(
      "table",
      { className: "ref-table" },
      h("thead", {}, h("tr", {}, headings.map((heading) => h("th", { scope: "col" }, heading)))),
      h(
        "tbody",
        {},
        rows.map((row) =>
          h(
            "tr",
            {},
            row.map((cell, index) => h("td", { className: index === 0 && wordColumn ? "ref-word" : null }, cell)),
          ),
        ),
      ),
    ),
  );
}

function section(entry) {
  return h(
    "section",
    { className: "reference-section", id: entry.id, "aria-labelledby": `${entry.id}-heading` },
    h("h2", { id: `${entry.id}-heading` }, entry.title),
    entry.intro ? h("p", {}, entry.intro) : null,
    table(["Word", "What it does"], entry.rows),
  );
}

async function start() {
  try {
    const [reference, course] = await Promise.all([
      fetch("/content/reference.json").then((response) => {
        if (!response.ok) throw new Error(`Could not load the reference (${response.status}).`);
        return response.json();
      }),
      loadCourse(),
    ]);
    document.title = `${reference.title} · Learn Lagom`;
    mountTopicBar(course, null);

    main.replaceChildren(
      h(
        "header",
        { className: "page-head" },
        h("p", { className: "crumbs" }, h("a", { href: "/" }, "Course"), " › Reference"),
        h("h1", {}, reference.title),
        h("p", { className: "lead" }, reference.lead),
      ),
      h(
        "nav",
        { "aria-label": "Reference sections" },
        h(
          "ul",
          { className: "reference-toc" },
          [...reference.sections, { id: "commands", title: "Command line" }].map((entry) =>
            h("li", {}, h("a", { href: `#${entry.id}` }, entry.title)),
          ),
        ),
      ),
      ...reference.sections.map(section),
      h(
        "section",
        { className: "reference-section", id: "commands", "aria-labelledby": "commands-heading" },
        h("h2", { id: "commands-heading" }, "Command line"),
        h(
          "p",
          {},
          "The lagom command works from any directory on a single .lagom file. In a folder with a Lagom.toml, run, build and test also compile every vendored package.",
        ),
        table(["Command", "What it does"], reference.commands, false),
      ),
      h(
        "p",
        { className: "practice-link" },
        "New to Lagom? ",
        h("a", { href: "/" }, "Start with the course"),
        " or ",
        h("a", { href: "/practice" }, "open the playground"),
        ".",
      ),
    );
  } catch (error) {
    showLoadError(main, error);
  }
}

mountSearch();
start();
