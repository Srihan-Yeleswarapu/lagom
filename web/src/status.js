// Lesson state derived from the progress store.

export function exercisesOf(lesson) {
  return lesson.body.filter((block) => block.type === "exercise");
}

// keep in step with lesson.js
export function examplePlaygroundId(lessonId, index) {
  return `${lessonId}#example-${index}`;
}

export function lessonFlags(progress, lesson) {
  const own = progress.get(lesson.id);
  const exercises = exercisesOf(lesson);
  const exercisesDone =
    exercises.length > 0 && exercises.every((exercise) => progress.get(exercise.id).completed);
  return {
    visited: own.visited,
    attempted: own.attempted,
    completed: own.completed || exercisesDone,
  };
}

// clears lesson flags, exercise completions, and playground drafts
export function resetLessonProgress(progress, lesson) {
  progress.clearLesson(lesson.id);
  lesson.body.forEach((block, index) => {
    if (block.type === "exercise") {
      progress.clearLesson(block.id);
      progress.removeDraft(block.id);
    } else if (block.type === "example") {
      progress.removeDraft(examplePlaygroundId(lesson.id, index));
    }
  });
}
