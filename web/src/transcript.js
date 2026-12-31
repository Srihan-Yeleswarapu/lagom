// Builds the output panel's transcript from compiler output and ask records.
// output lines so far; asks: [{ prompt, transcript, answer }]; entries: { kind: "say" | "prompt" | "answer" | "end", text }.
export function buildTranscript(output, asks = []) {
  const entries = [];
  let pos = 0;

  for (const ask of asks) {
    const at = findPromptIndex(output, ask.transcript, pos);
    if (at === null) {
      // prompt not in output yet (live ask)
      pushSays(entries, output.slice(pos));
      pos = output.length;
    } else {
      pushSays(entries, output.slice(pos, at));
      pos = at;
      if (output[pos] === ask.prompt) pos += 1;
    }
    entries.push({ kind: "prompt", text: ask.prompt });
    if (typeof ask.answer === "string") {
      entries.push({ kind: "answer", text: ask.answer });
    } else if (ask.answer === null) {
      entries.push({ kind: "end", text: "No more input. The program needs another answer." });
    }
  }

  pushSays(entries, output.slice(pos));
  return entries;
}

// first n >= from where output.slice(0, n) joins to transcript, or null
function findPromptIndex(output, transcript, from) {
  for (let n = from; n <= output.length; n += 1) {
    if (output.slice(0, n).join("\n") === transcript) return n;
  }
  return null;
}

function pushSays(entries, lines) {
  for (const text of lines) entries.push({ kind: "say", text });
}

export function transcriptText(entries) {
  return entries.map((entry) => entry.text).join("\n");
}
