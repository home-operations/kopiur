import type { AttentionProblem } from "./attention";

/**
 * The operator writes its remedy into the condition message after `Fix:`; the
 * row gives it the fix plate instead of leaving it mid-sentence. A message
 * without one is all "what".
 */
export function splitFix(message: string): AttentionProblem {
  const match = /(^|[\s.;])Fix: /.exec(message);
  if (match === null) return { what: message };
  const at = match.index + (match[1] ?? "").length;
  const what = message.slice(0, at).trim();
  const fix = message.slice(at + "Fix: ".length).trim();
  return what.length > 0 && fix.length > 0 ? { what, fix } : { what: message };
}
