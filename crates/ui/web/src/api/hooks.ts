/**
 * One TanStack Query hook per `/api/v1` endpoint, and one mutation per action.
 *
 * Every hook is built on `useApiQuery` / `useApiMutation`, which pin the two
 * things a route must never get wrong: the error type is always
 * `ApiProblemError` (the client throws nothing else, and TanStack swallows
 * aborts), and the query key names the endpoint and *every* parameter that
 * changes its answer.
 *
 * Two contract facts shape these hooks:
 *
 * - `/me` is **namespace-scoped** (addenda item 17): its capability flags are
 *   the answer for the `?namespace=` it was asked about, so the key carries
 *   the namespace and a namespace switch is a different query — never one
 *   cached answer across all of them.
 * - `/events` is a **per-object feed** (addenda item 22) that requires
 *   `namespace`, `kind` and `name`; it has no global form and the hook's
 *   signature says so.
 *
 * Stale times: topology 30s, lists and details 15s, doctor 60s, the static
 * gate registry 5 minutes.
 *
 * Lists, status, the overview and open objects **poll** (`hooks/polling.ts`):
 * about every 5s while the answer shows work in flight (`hooks/busy.ts`) or
 * an action was just taken, 20s otherwise, slower for the topology and the
 * overview's doctor subset, never in a hidden tab, backing off while a read
 * keeps failing. The full doctor, the gate registry, `/me`, a search and a
 * directory listing do not.
 *
 * This module is the one import path routes use; the hooks live by resource
 * under `hooks/`: `keys` (paths, stale times, query keys), `core` (the two
 * primitives), `polling` and `busy` (the pace of a read), then `fleet`, `repositories`, `snapshots`, `browse` and
 * `workloads`.
 */

export * from "./hooks/keys";
export * from "./hooks/core";
export * from "./hooks/fleet";
export * from "./hooks/repositories";
export * from "./hooks/snapshots";
export * from "./hooks/browse";
export * from "./hooks/workloads";
