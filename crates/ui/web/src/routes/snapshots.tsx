import { Link, createFileRoute } from "@tanstack/react-router";
import { Camera, Filter } from "lucide-react";
import { useState } from "react";

import { type SnapshotListParams, useSnapshots } from "../api/hooks";
import { problemKind } from "../api/problem";
import { EmptyState } from "../components/EmptyState";
import { ErrorState } from "../components/ErrorState";
import { readState } from "../components/readState";
import { StaleNotice } from "../components/StaleNotice";
import { Finding } from "../components/Finding";
import { LoadingState } from "../components/LoadingState";
import { Pager } from "../components/Pager";
import { ActionButton } from "../components/ActionButton";
import { nameQuery } from "../components/nameFilter";
import { SnapshotFilters } from "../components/SnapshotFilters";
import { DEFAULT_LIMIT, countParam, listParam, textParam } from "../components/snapshotSearch";
import { useClearFilters } from "../components/useNameQuery";
import { SNAPSHOT_COLUMNS } from "../components/listColumns";
import { SnapshotTable } from "../components/SnapshotTable";
import { parseSort, sortParam } from "../components/tableColumns";
import { healthLamp } from "../components/health";
import {
  ORIGIN_FILTERS,
  PHASE_FILTERS,
  isOriginFilter,
  isPhaseFilter,
} from "../components/snapshot";
import { useCurrentNamespace } from "../util/namespace";
import { pageWindow } from "../util/pagination";
import { useNow } from "../util/useNow";

/**
 * Snapshots — every `Snapshot` resource the caller may see, filtered by the
 * URL.
 *
 * **The URL is the state.** The filters, the name search and the page window
 * live in the address bar, so a filtered view is a link an operator can paste
 * into an incident channel and a colleague sees the same rows. Nothing is
 * held in component state except a name still being typed.
 *
 * **The name search is the server's.** The list is paged, so a filter applied
 * in the browser would search one page of it; `?q=` is sent instead (matched
 * against the snapshot's name), once typing pauses, and starts from the first
 * page.
 *
 * **A value the server would refuse is kept and named, never silently
 * dropped.** `?phase=Succeeded` (wrong case) or `?origin=cron` would be a 400,
 * so it is not sent — but it stays in the URL and the page says which value it
 * ignored and what the accepted ones are. Dropping it would run an unfiltered
 * list under a heading that claimed to be filtered, which is the same class of
 * mistake the doctor route's windows made. The vocabularies are the *server's*
 * (`components/snapshot.ts`), so an accepted value cannot be spelled wrong
 * here either.
 *
 * **An over-cap answer is not an error.** `/snapshots` refuses rather than
 * truncating — silently returning the first N rows of a backup list reads as
 * "these are all my backups" — so the 422 renders as "narrow the filter", with
 * the server's own count, cap and remedy, and the filter bar still on the page
 * to narrow with.
 */
export interface SnapshotsSearch {
  repository?: string;
  repositoryKind?: string;
  repositoryNamespace?: string;
  policy?: string;
  origin?: string;
  phase?: string;
  /** The name search, sent to the server as `q`. */
  q?: string;
  offset?: number;
  limit?: number;
}

/** The two `?repositoryKind=` tokens `RepositoryKindPath::parse` takes. */
const KIND_FILTERS = [
  { value: "repository", label: "Repository (namespaced)" },
  { value: "cluster-repository", label: "ClusterRepository (cluster-scoped)" },
] as const;

function isKindFilter(value: unknown): boolean {
  return typeof value === "string" && KIND_FILTERS.some((kind) => kind.value === value);
}

/** The search keys that narrow the list (not its order, window or scope). */
const FILTER_KEYS = [
  "repository",
  "repositoryKind",
  "repositoryNamespace",
  "policy",
  "origin",
  "phase",
  "q",
] as const;

export const Route = createFileRoute("/snapshots")({
  validateSearch: (search: Record<string, unknown>): SnapshotsSearch => {
    const out: SnapshotsSearch = {};
    for (const key of [
      "repository",
      "repositoryKind",
      "repositoryNamespace",
      "policy",
      "origin",
      "phase",
    ] as const) {
      const value = textParam(search[key]);
      if (value !== undefined) {
        out[key] = value;
      }
    }
    const q = nameQuery(search.q);
    if (q !== undefined) {
      out.q = q;
    }
    const offset = countParam(search.offset);
    if (offset !== undefined) {
      out.offset = offset;
    }
    const limit = countParam(search.limit);
    if (limit !== undefined) {
      out.limit = limit;
    }
    return out;
  },
  component: Snapshots,
});

/** A filter the URL asked for that the request could not carry. */
interface IgnoredFilter {
  key: string;
  value: string;
  accepted: string;
}

function Snapshots() {
  const namespace = useCurrentNamespace();
  // Re-normalised here, not just in `validateSearch`: the router hands render
  // the raw parsed value for a key the validator dropped.
  const search: Record<string, unknown> = Route.useSearch();
  const asked = {
    repository: textParam(search.repository),
    repositoryKind: textParam(search.repositoryKind),
    repositoryNamespace: textParam(search.repositoryNamespace),
    policy: textParam(search.policy),
    origin: textParam(search.origin),
    phase: textParam(search.phase),
    q: nameQuery(search.q),
    // Only a key the server sorts by: a stale or mistyped one is dropped
    // rather than sent for a 400.
    sort: sortParam(parseSort(search.sort, SNAPSHOT_COLUMNS)),
  };
  const offset = countParam(search.offset) ?? 0;
  const limit = countParam(search.limit) ?? DEFAULT_LIMIT;

  const ignored: IgnoredFilter[] = [];
  // Each value of a list is judged on its own: one the server would refuse is
  // named and left out, and the rest are still sent.
  const usable = (key: "origin" | "phase" | "repositoryKind"): string | undefined => {
    const accepts =
      key === "origin" ? isOriginFilter : key === "phase" ? isPhaseFilter : isKindFilter;
    const vocabulary =
      key === "origin"
        ? ORIGIN_FILTERS.map((f) => f.value)
        : key === "phase"
          ? PHASE_FILTERS.map((f) => f.value)
          : KIND_FILTERS.map((f) => f.value);
    const kept: string[] = [];
    for (const value of listParam(asked[key])) {
      if (accepts(value)) {
        kept.push(value);
      } else {
        ignored.push({ key, value, accepted: vocabulary.join(", ") });
      }
    }
    return kept.length > 0 ? kept.join(",") : undefined;
  };

  const params: SnapshotListParams = {
    namespace,
    repository: asked.repository,
    repositoryKind: usable("repositoryKind"),
    repositoryNamespace: asked.repositoryNamespace,
    policy: asked.policy,
    origin: usable("origin"),
    phase: usable("phase"),
    q: asked.q,
    offset: offset > 0 ? offset : undefined,
    limit,
    sort: asked.sort,
  };

  // Paging, sorting and filtering change the request, and the rows on screen
  // stay until the new ones arrive — a skeleton between two pages took the
  // table, the pager and the reader's focus with it. Only within one
  // namespace: another scope's rows are never shown under this one's name.
  const snapshots = useSnapshots(params, {
    keepPrevious: (previous) => keyNamespace(previous) === namespace,
  });
  // A refresh that fails keeps the rows under a line saying they are old; a
  // refused one (403) takes them away (`readState.ts`).
  const read = readState(snapshots);
  const arriving = read.state === "ready" && snapshots.isPlaceholderData;
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  // The table's Columns menu is drawn at the end of the filter row, which
  // stays mounted while the table under it comes and goes.
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const scope = namespace ?? "all namespaces";
  // Read defensively rather than trusting the body's shape. The declared
  // `Page<SnapshotRow>` is what a healthy kopiur-ui sends; a proxy, a sign-in
  // page or a version skew can put something else on the wire, and a route that
  // indexed into it would take the whole page to the error boundary — a blank
  // screen where an empty state belongs.
  const page = read.state === "ready" ? read.data : undefined;
  const items = page?.items ?? [];
  const total = page?.total ?? items.length;
  const serverWindow = { offset: page?.offset ?? 0, limit: page?.limit ?? limit };
  // Every step keeps the filters; back to the first page drops `offset`
  // rather than spelling `offset=0` — one view must not have two URLs.
  const stepBase: Record<string, string | number> = firstPage(asked, namespace);
  if (serverWindow.limit !== DEFAULT_LIMIT) {
    stepBase.limit = serverWindow.limit;
  }
  const pager = (
    <Pager
      label="Snapshot pages"
      pending={arriving}
      page={pageWindow({ ...serverWindow, shown: items.length, total })}
      step={(to, children) => (
        <Link
          className="button"
          to="/snapshots"
          search={to > 0 ? { ...stepBase, offset: to } : stepBase}
        >
          {children}
        </Link>
      )}
    />
  );
  // Whether anything narrows the list: an empty answer then means "no match",
  // not "no snapshots", and the way out is to clear the filters.
  const filtered = FILTER_KEYS.some((key) => asked[key] !== undefined);
  const clearFilters = useClearFilters(FILTER_KEYS);
  const overCap =
    read.state === "failed" && problemKind(read.problem) === "list-too-large"
      ? read.problem
      : undefined;

  return (
    <div className="page">
      <section className="toolbar" aria-label="Filters">
        <SnapshotFilters search={asked} namespace={namespace} limit={limit} />
        <div className="toolbar__end" ref={setToolsSlot} />
      </section>

      {ignored.map((filter) => (
        <p className="page__prose" role="status" key={filter.key}>
          This link asked for <span className="mono">{filter.key}</span> ={" "}
          <span className="mono">{filter.value}</span>, which the operator would reject, so it was
          ignored. Accepted values: <span className="mono">{filter.accepted}</span>.
        </p>
      ))}

      <section
        className="page__section"
        aria-label="Snapshots"
        aria-busy={arriving ? "true" : undefined}
      >
        {read.state === "ready" && read.stale !== null ? (
          <StaleNotice stale={read.stale} onRetry={() => void snapshots.refetch()} />
        ) : null}
        {read.state === "loading" ? (
          <LoadingState what="snapshots" rows={8} />
        ) : overCap !== undefined ? (
          <div className="state">
            <h2 className="state__title">
              <Filter size={18} strokeWidth={1.75} aria-hidden="true" />
              <span>Too many snapshots to list — narrow the filter</span>
            </h2>
            <Finding
              what={overCap.what}
              why={overCap.why}
              fix={overCap.fix}
              lamp={healthLamp("degraded")}
            />
            <p className="state__body">
              Narrow the filter above by repository or policy to see a list.
            </p>
          </div>
        ) : read.state === "failed" ? (
          <ErrorState
            problem={read.problem}
            what="snapshots"
            onRetry={() => void snapshots.refetch()}
          />
        ) : items.length === 0 && total > 0 ? (
          <>
            <EmptyState title="This page is past the end of the list" icon={Camera}>
              The filter matches {total} {total === 1 ? "snapshot" : "snapshots"}, but this link
              starts after the last one, often because retention pruned rows since it was saved.
              <div className="state__actions">
                <Link className="button" to="/snapshots" search={firstPage(asked, namespace)}>
                  Back to the first page
                </Link>
              </div>
            </EmptyState>
            {pager}
          </>
        ) : items.length === 0 && filtered ? (
          <EmptyState
            title="No snapshots match"
            icon={Camera}
            action={<ActionButton onClick={clearFilters}>Clear filters</ActionButton>}
          >
            Nothing in {scope} matches these filters. A name is matched as typed, anywhere in the
            snapshot&apos;s name.
          </EmptyState>
        ) : items.length === 0 ? (
          <EmptyState title={`No snapshots in ${scope}`} icon={Camera}>
            Snapshots appear when a <span className="mono">SnapshotSchedule</span> fires, when one
            is started from a policy, or when a catalog scan finds one.
          </EmptyState>
        ) : (
          <>
            <SnapshotTable rows={items} now={now} toolsSlot={toolsSlot} />
            {pager}
          </>
        )}
      </section>
    </div>
  );
}

/** The `namespace` a snapshots query key was asked for (`queryKeys.snapshots`). */
function keyNamespace(key: readonly unknown[]): string | undefined {
  const params = key[1];
  if (typeof params !== "object" || params === null || !("namespace" in params)) return undefined;
  return typeof params.namespace === "string" ? params.namespace : undefined;
}

/** The search a link back to page one carries: every filter, and no window. */
function firstPage(
  search: Record<string, string | undefined>,
  namespace: string | undefined,
): Record<string, string> {
  const base: Record<string, string> = {};
  for (const [key, value] of Object.entries(search)) {
    if (value !== undefined) {
      base[key] = value;
    }
  }
  if (namespace !== undefined) {
    base.namespace = namespace;
  }
  return base;
}
