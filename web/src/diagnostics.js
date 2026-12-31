// Converts compiler diagnostics into the UI's Diagnostic shape: { severity, code, message, start, end, rendered, notes, fix }.
// Compiler positions: 1-based line, 1-based scalar column, exclusive end; editor offsets are UTF-16.

const SEVERITY = { error: "error", warning: "warning" };

export function lineStarts(source) {
  const starts = [0];
  for (let i = 0; i < source.length; i += 1) {
    if (source.charCodeAt(i) === 10) starts.push(i + 1);
  }
  return starts;
}

// clamps out-of-range positions so stale diagnostics never throw
export function positionToOffset(source, starts, line, column) {
  const index = Math.min(Math.max(line, 1), starts.length) - 1;
  let offset = starts[index];
  const lineEnd = index + 1 < starts.length ? starts[index + 1] - 1 : source.length;
  for (let scalar = 1; scalar < column && offset < lineEnd; scalar += 1) {
    const codePoint = source.codePointAt(offset);
    offset += codePoint > 0xffff ? 2 : 1;
  }
  return Math.min(offset, source.length);
}

function toPosition(source, starts, line, column) {
  return {
    line,
    column,
    offset: positionToOffset(source, starts, line, column),
  };
}

// wire is one item from lagom_web's JSON
export function fromWireDiagnostic(source, starts, wire) {
  const start = toPosition(source, starts, wire.line, wire.column);
  const end =
    wire.endLine != null && wire.endColumn != null
      ? toPosition(source, starts, wire.endLine, wire.endColumn)
      : null;
  if (end && end.offset < start.offset) end.offset = start.offset;
  return {
    severity: SEVERITY[wire.severity] ?? "info",
    code: wire.code ?? null,
    message: wire.message ?? "",
    start,
    end,
    rendered: wire.rendered ?? wire.message ?? "",
    notes: Array.isArray(wire.notes) ? wire.notes.map(String) : [],
    fix: wire.fix ?? null,
  };
}

export function fromWireDiagnostics(source, wire) {
  if (!Array.isArray(wire)) return [];
  const starts = lineStarts(source);
  return wire.map((item) => fromWireDiagnostic(source, starts, item));
}

// CodeMirror ranges; no end means a one-character range
export function toEditorRanges(diagnostics, sourceLength) {
  return diagnostics.map((d) => {
    const from = Math.min(d.start.offset, sourceLength);
    const to = d.end ? Math.min(d.end.offset, sourceLength) : Math.min(from + 1, sourceLength);
    return { from, to: Math.max(to, from), severity: d.severity, message: d.message };
  });
}
