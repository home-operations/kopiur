/**
 * How the Snapshots list reads its URL: each parameter as the reader wrote
 * it, whatever the router made of it first.
 */
import { repositoryKey } from "./pickerChoices";

/** The page size when the URL does not say — the server's own default. */
export const DEFAULT_LIMIT = 50;

/**
 * One text filter as the reader wrote it — **total over `unknown`**.
 *
 * The router hands the component the raw parsed value for a key
 * `validateSearch` dropped, so the declared `string` is not something render
 * may rely on: `?policy=3` arrives as the number `3`, and calling `.trim()` on
 * it would throw inside render and take the route to its error boundary. A
 * number or boolean is rendered back as written, so a message can name the
 * reader's own value.
 */
export function textParam(value: unknown): string | undefined {
  if (typeof value === "string") {
    const text = value.trim();
    return text.length > 0 ? text : undefined;
  }
  return typeof value === "number" || typeof value === "boolean" ? String(value) : undefined;
}

/** A comma-separated list filter's values: trimmed, blanks dropped, each once. */
export function listParam(value: string | undefined): string[] {
  return [
    ...new Set(
      (value ?? "")
        .split(",")
        .map((part) => part.trim())
        .filter((part) => part.length > 0),
    ),
  ];
}

/**
 * The repositories a URL names, as the filter's qualified keys. A bare name
 * from an older link is qualified with its `repositoryKind` and
 * `repositoryNamespace` (else the listing's namespace) where those say where
 * it is; one they cannot place is kept bare, for the server to locate.
 */
export function repositoryEntries(
  search: Record<string, string | undefined>,
  namespace: string | undefined,
): string[] {
  const cluster = search.repositoryKind === "cluster-repository";
  const home = search.repositoryNamespace ?? namespace;
  return listParam(search.repository).map((entry) => {
    if (entry.includes("/")) return entry;
    if (cluster) return repositoryKey("cluster-repository", undefined, entry);
    return home === undefined ? entry : repositoryKey("repository", home, entry);
  });
}

/** A non-negative whole number, or `undefined` for anything else. */
export function countParam(value: unknown): number | undefined {
  const raw = typeof value === "string" ? Number(value) : value;
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw < 0) {
    return undefined;
  }
  return Math.floor(raw);
}
