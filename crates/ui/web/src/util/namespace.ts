/**
 * The namespace the console is currently scoped to, read from the URL.
 *
 * `?namespace=` is the scope: the shell re-asks `/me` with it (capabilities
 * are namespace-scoped, addenda item 17) and every list route passes it on.
 * `undefined` means cluster-wide. The URL is the state so a scoped view is
 * shareable and survives a reload.
 */

import { defaultParseSearch, useRouterState } from "@tanstack/react-router";

/**
 * Read `namespace` out of a parsed search object; empty or absent is "none".
 *
 * The router reads every search value as JSON, so a namespace is not always a
 * string by the time it gets here: `?namespace=123` arrives as the number
 * `123`, `?namespace=true` as a boolean. Those are legal namespace names (a
 * DNS label may be all digits), and treating a non-string as "none" silently
 * widened the page from one namespace to **every** namespace. They are read
 * back as the names they are.
 *
 * A number is only as exact as JSON left it — `1e3` is not recoverable from
 * `1000`. That is why the app's router does not let it get that far: its
 * search parser (`parseSearch`, below) reads `namespace` from the address
 * itself, so what arrives here is already the exact name, in every route's
 * `beforeLoad` as much as in a component. The coercion stays for a router
 * built without it.
 */
export function namespaceFromSearch(search: unknown): string | undefined {
  if (typeof search !== "object" || search === null) {
    return undefined;
  }
  const value: unknown = (search as Record<string, unknown>).namespace;
  if (typeof value === "string") {
    return value.length > 0 ? value : undefined;
  }
  if (typeof value === "number") {
    return Number.isFinite(value) ? String(value) : undefined;
  }
  if (typeof value === "boolean") {
    return String(value);
  }
  // JSON `null` is the name "null"; an absent key is `undefined`.
  return value === null ? "null" : undefined;
}

/**
 * Read `namespace` out of the address's own query string, exactly as it was
 * written — before anything has parsed it as JSON.
 *
 * The one transformation undone is the router's own: it writes a string that
 * would otherwise parse as something else in quotes (`namespace=%22123%22`),
 * so a quoted value is unquoted.
 */
export function namespaceFromSearchString(search: string): string | undefined {
  const raw = new URLSearchParams(search).get("namespace");
  if (raw === null || raw.length === 0) {
    return undefined;
  }
  if (raw.startsWith('"')) {
    try {
      const unquoted: unknown = JSON.parse(raw);
      if (typeof unquoted === "string") {
        return unquoted.length > 0 ? unquoted : undefined;
      }
    } catch {
      // Not the router's quoting; a name that happens to start with a quote.
    }
  }
  return raw;
}

/**
 * The router's search parser: the default (each value read as JSON), except
 * that `namespace` is the name exactly as the address wrote it.
 *
 * It has to be done here, and not by whoever reads the value: the router
 * rewrites the address from the parsed search, so a namespace it parsed as a
 * number is *written back* as that number — `?namespace=1e3` becomes
 * `?namespace=1000` before any route has looked at it. Every router the app
 * builds takes this (`main.tsx`, and the tests' `mountApp`).
 */
export function parseSearch(search: string): Record<string, unknown> {
  const parsed: Record<string, unknown> = defaultParseSearch(search);
  const namespace = namespaceFromSearchString(search);
  if (namespace !== undefined) {
    parsed.namespace = namespace;
  }
  return parsed;
}

/** The current `?namespace=`, or `undefined` for cluster-wide. */
export function useCurrentNamespace(): string | undefined {
  return useRouterState({
    // The address when it carries one (exact); the parsed search otherwise —
    // a router with a custom search serializer need not keep it in the string.
    select: (state) =>
      namespaceFromSearchString(state.location.searchStr) ??
      namespaceFromSearch(state.location.search),
  });
}
