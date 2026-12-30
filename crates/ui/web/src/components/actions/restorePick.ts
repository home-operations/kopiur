/**
 * What typed text and Enter choose in the restore form's pickers.
 *
 * The console's ordinary picker is forgiving: Enter takes the only option
 * that *contains* what was typed. For a filter that is a convenience. For a
 * restore it is how `db-1` becomes `db-10`, or `prod` becomes `prod-eu`, and
 * the wrong data is written into the wrong place. So here Enter takes only
 * what was typed, exactly:
 *
 * - the one listed object with that exact name (taken with its namespace);
 * - a reference typed in full, listed or not;
 * - otherwise the text itself, as a name the list does not hold;
 * - and a name listed more than once (the same name in two namespaces) is
 *   refused, with the candidates, rather than resolved by position.
 */

import type { PickerOption, TypedAnswer } from "../PickerOptions";

/** The name out of `namespace/name` or a repository key. */
function lastPart(value: string): string {
  return value.split("/").at(-1) ?? value;
}

/** For options whose value is `namespace/name` or a repository's qualified key. */
export function resolveRef(
  text: string,
  options: readonly PickerOption[],
): TypedAnswer | undefined {
  const typed = text.trim();
  if (typed.length === 0) return undefined;
  if (typed.includes("/")) {
    const exact = options.find((option) => option.value === typed);
    return exact !== undefined ? { take: typed, option: exact } : { take: typed };
  }
  const named = options.filter((option) => lastPart(option.value) === typed);
  const [only] = named;
  if (only === undefined) return { take: typed };
  if (named.length === 1) return { take: only.value, option: only };
  return {
    refuse: `${typed} is listed more than once (${named
      .map((option) => option.value)
      .join(", ")}). Pick one, or type it in full.`,
  };
}

/** For options whose value is a plain name (a namespace). */
export function resolveName(
  text: string,
  options: readonly PickerOption[],
): TypedAnswer | undefined {
  const typed = text.trim();
  if (typed.length === 0) return undefined;
  const exact = options.find((option) => option.value === typed);
  return exact !== undefined ? { take: typed, option: exact } : { take: typed };
}
