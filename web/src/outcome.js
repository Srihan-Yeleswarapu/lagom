// Converts worker JSON into UI outcomes; diagnostics go through diagnostics.js.
import { fromWireDiagnostics } from "./diagnostics.js";

export const RUN_LABELS = {
  completed: "Finished.",
  "compile-error": "Did not compile.",
  panicked: "Stopped with an error.",
  failed: "The program failed.",
  stopped: "Stopped by you.",
  superseded: "Replaced by a newer run.",
  error: "The compiler could not run.",
};

export function toCheckOutcome(source, result) {
  const diagnostics = fromWireDiagnostics(source, result?.diagnostics);
  const hasError = diagnostics.some((d) => d.severity === "error");
  return {
    kind: result?.ok && !hasError ? "ok" : "errors",
    diagnostics,
  };
}

export function toRunOutcome(source, result) {
  const diagnostics = fromWireDiagnostics(source, result?.diagnostics);
  const kind = ["completed", "compile-error", "panicked", "failed"].includes(result?.status)
    ? result.status
    : "error";
  return {
    kind,
    label: RUN_LABELS[kind],
    output: Array.isArray(result?.output) ? result.output.map(String) : [],
    message: typeof result?.message === "string" ? result.message : null,
    report: typeof result?.report === "string" ? result.report : null,
    diagnostics,
  };
}

export function localOutcome(kind, message = null) {
  return {
    kind,
    label: RUN_LABELS[kind] ?? RUN_LABELS.error,
    output: [],
    message,
    report: null,
    diagnostics: [],
  };
}
