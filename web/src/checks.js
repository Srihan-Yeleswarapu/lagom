// Evaluates an exercise's checks: "compiles"; "output" with stdin/expect lines; "source" with a regex matches/flags.
// runner: { check(source), run(source, { stdin }) } returning an outcome from outcome.js.

export async function evaluateChecks(exercise, source, runner) {
  const results = [];
  const compile = await runner.check(source);
  // compiler did not run: show its label, not "does not compile"
  if (compile.kind === "superseded" || compile.kind === "error") {
    return exercise.checks.map((check) => ({
      id: check.id,
      description: check.description,
      passed: false,
      superseded: compile.kind === "superseded",
      detail: compile.label,
    }));
  }
  const compiles = compile.kind === "ok";

  for (const check of exercise.checks) {
    results.push(await evaluateOne(check, source, compiles, runner));
  }
  return results;
}

async function evaluateOne(check, source, compiles, runner) {
  const base = { id: check.id, description: check.description };

  if (check.kind === "compiles") {
    return { ...base, passed: compiles, detail: compiles ? null : "The program does not compile yet." };
  }

  if (check.kind === "source") {
    let regex;
    try {
      regex = new RegExp(check.matches, check.flags ?? "m");
    } catch (error) {
      return { ...base, passed: false, detail: `Bad check definition: ${error.message}` };
    }
    const passed = regex.test(source);
    return { ...base, passed, detail: passed ? null : "The code does not contain the required part yet." };
  }

  if (check.kind === "output") {
    if (!compiles) {
      return { ...base, passed: false, detail: "The program does not compile yet." };
    }
    const outcome = await runner.run(source, { stdin: (check.stdin ?? []).join("\n") });
    if (outcome.kind === "superseded") {
      return { ...base, passed: false, superseded: true, detail: outcome.label };
    }
    if (outcome.kind !== "completed") {
      const reason = outcome.message ? ` ${outcome.message}` : "";
      return { ...base, passed: false, detail: `${outcome.label}${reason}` };
    }
    const passed = sameLines(outcome.output, check.expect);
    return {
      ...base,
      passed,
      detail: passed ? null : `Expected ${JSON.stringify(check.expect)} but got ${JSON.stringify(outcome.output)}.`,
    };
  }

  return { ...base, passed: false, detail: `Unknown check kind "${check.kind}".` };
}

function sameLines(actual, expected) {
  return actual.length === expected.length && actual.every((line, i) => line === expected[i]);
}

// all checks passed; zero checks is not complete
export function allPassed(results) {
  return results.length > 0 && results.every((result) => result.passed);
}
