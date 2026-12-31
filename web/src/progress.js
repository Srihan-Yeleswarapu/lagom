// Local learning progress and drafts in localStorage; nothing goes to a server.
// visited, attempted, and completed are separate flags per lesson.

export const PROGRESS_KEY = "lagom.progress.v1";
export const DRAFTS_KEY = "lagom.drafts.v1";
const EXPORT_FORMAT = "lagom-progress";
const EXPORT_VERSION = 1;

const EMPTY = { visited: false, attempted: false, completed: false };

// highest state first: completed, attempted, visited
export const STATUS_LABELS = {
  "not-started": "Not started",
  visited: "Visited",
  attempted: "Attempted",
  completed: "Completed",
};

export function statusOf(flags) {
  if (flags?.completed) return "completed";
  if (flags?.attempted) return "attempted";
  if (flags?.visited) return "visited";
  return "not-started";
}

export function createProgressStore(storage) {
  let persistent = true;

  function read(key, fallback) {
    try {
      const raw = storage.getItem(key);
      if (raw === null || raw === undefined) return fallback;
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === "object" ? parsed : fallback;
    } catch {
      return fallback;
    }
  }

  function write(key, value) {
    try {
      storage.setItem(key, JSON.stringify(value));
    } catch {
      // storage full or blocked: keep going in memory
      persistent = false;
    }
  }

  function lessons() {
    return read(PROGRESS_KEY, {}).lessons ?? {};
  }

  function setFlag(lessonId, flag) {
    const all = lessons();
    const current = { ...EMPTY, ...all[lessonId] };
    if (current[flag]) return current;
    current[flag] = true;
    write(PROGRESS_KEY, { lessons: { ...all, [lessonId]: current } });
    return current;
  }

  return {
    // false after a failed write; the UI warns that progress will not persist
    get persistent() {
      return persistent;
    },

    get(lessonId) {
      return { ...EMPTY, ...lessons()[lessonId] };
    },

    markVisited: (lessonId) => setFlag(lessonId, "visited"),
    markAttempted: (lessonId) => setFlag(lessonId, "attempted"),
    markCompleted: (lessonId) => setFlag(lessonId, "completed"),

    // clears the flags, not the drafts
    clearLesson(lessonId) {
      const all = { ...lessons() };
      delete all[lessonId];
      write(PROGRESS_KEY, { lessons: all });
    },

    getDraft(playgroundId) {
      const value = read(DRAFTS_KEY, {})[playgroundId];
      return typeof value === "string" ? value : null;
    },

    saveDraft(playgroundId, source) {
      write(DRAFTS_KEY, { ...read(DRAFTS_KEY, {}), [playgroundId]: source });
    },

    removeDraft(playgroundId) {
      const drafts = { ...read(DRAFTS_KEY, {}) };
      delete drafts[playgroundId];
      write(DRAFTS_KEY, drafts);
    },

    exportJson() {
      return JSON.stringify(
        {
          format: EXPORT_FORMAT,
          version: EXPORT_VERSION,
          lessons: lessons(),
          drafts: read(DRAFTS_KEY, {}),
        },
        null,
        2,
      );
    },

    // merges an export: flags are OR-ed, drafts only fill gaps.
    // returns { lessons, drafts } counts; throws on a bad document.
    importJson(text) {
      const doc = JSON.parse(text);
      if (!doc || doc.format !== EXPORT_FORMAT || doc.version !== EXPORT_VERSION) {
        throw new Error("This file is not a Lagom progress export.");
      }
      const incoming = doc.lessons && typeof doc.lessons === "object" ? doc.lessons : {};
      const incomingDrafts = doc.drafts && typeof doc.drafts === "object" ? doc.drafts : {};

      const merged = { ...lessons() };
      let lessonCount = 0;
      for (const [id, flags] of Object.entries(incoming)) {
        if (!flags || typeof flags !== "object") continue;
        const current = { ...EMPTY, ...merged[id] };
        merged[id] = {
          visited: current.visited || flags.visited === true,
          attempted: current.attempted || flags.attempted === true,
          completed: current.completed || flags.completed === true,
        };
        lessonCount += 1;
      }
      write(PROGRESS_KEY, { lessons: merged });

      const drafts = { ...read(DRAFTS_KEY, {}) };
      let draftCount = 0;
      for (const [id, source] of Object.entries(incomingDrafts)) {
        if (typeof source === "string" && drafts[id] === undefined) {
          drafts[id] = source;
          draftCount += 1;
        }
      }
      write(DRAFTS_KEY, drafts);
      return { lessons: lessonCount, drafts: draftCount };
    },
  };
}
