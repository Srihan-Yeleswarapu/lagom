// Course content: outline and lesson JSON fetched as static files.
// Loaders use absolute paths because lesson URLs (/lesson/<id>) sit one level deep.
const CONTENT = "/content";

export function flattenOutline(course) {
  return course.topics.flatMap((topic) =>
    topic.lessons.map((id) => ({ id, topicId: topic.id, topicTitle: topic.title })),
  );
}

// null when the lesson is not in the outline
export function neighbours(course, id) {
  const order = flattenOutline(course).map((entry) => entry.id);
  const at = order.indexOf(id);
  if (at < 0) return null;
  return {
    prev: at > 0 ? order[at - 1] : null,
    next: at < order.length - 1 ? order[at + 1] : null,
  };
}

export function lessonHref(id) {
  return `/lesson/${encodeURIComponent(id)}`;
}

async function fetchJson(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Could not load ${url} (${response.status}).`);
  return response.json();
}

export function loadCourse() {
  return fetchJson(`${CONTENT}/course.json`);
}

export function loadLesson(id) {
  return fetchJson(`${CONTENT}/lessons/${encodeURIComponent(id)}.json`);
}

export async function loadAllLessons(course) {
  const entries = await Promise.all(
    flattenOutline(course).map(async ({ id }) => [id, await loadLesson(id)]),
  );
  return Object.fromEntries(entries);
}
