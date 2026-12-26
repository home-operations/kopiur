import { Link, createFileRoute, useNavigate } from "@tanstack/react-router";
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
import { PickerField } from "../components/PickerField";
import { PolicyField, RepositoryField } from "../components/ResourceFields";
import { repositoryKey } from "../components/pickerChoices";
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
 * **The URL is the state.** All seven filters and the page window live in the
 * address bar, so a filtered view is a link an operator can paste into an
 * incident channel and a colleague sees the same rows. Nothing is held in
 * component state except the unsubmitted contents of the form.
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
  offset?: number;
  limit?: number;
}

/** The page size when the URL does not say — the server's own default. */
const DEFAULT_LIMIT = 50;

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
function textParam(value: unknown): string | undefined {
  if (typeof value === "string") {
    const text = value.trim();
    return text.length > 0 ? text : undefined;
  }
  return typeof value === "number" || typeof value === "boolean" ? String(value) : undefined;
}

/** A comma-separated list filter's values: trimmed, blanks dropped, each once. */
function listParam(value: string | undefined): string[] {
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
function repositoryEntries(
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
function countParam(value: unknown): number | undefined {
  const raw = typeof value === "string" ? Number(value) : value;
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw < 0) {
    return undefined;
  }
  return Math.floor(raw);
}

/** The two `?repositoryKind=` tokens `RepositoryKindPath::parse` takes. */
const KIND_FILTERS = [
  { value: "repository", label: "Repository (namespaced)" },
  { value: "cluster-repository", label: "ClusterRepository (cluster-scoped)" },
] as const;

function isKindFilter(value: unknown): boolean {
  return typeof value === "string" && KIND_FILTERS.some((kind) => kind.value === value);
}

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
  const overCap =
    read.state === "failed" && problemKind(read.problem) === "list-too-large"
      ? read.problem
      : undefined;

  return (
    <div className="page">
      <section className="toolbar" aria-label="Filters">
        <Filters search={asked} namespace={namespace} limit={limit} />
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
        ) : items.length === 0 ? (
          <EmptyState title={`No snapshots in ${scope}`} icon={Camera}>
            Snapshots appear when a <span className="mono">SnapshotSchedule</span> fires, when one
            is started from a policy, or when a catalog scan finds one. If you expected rows, check
            the filters above.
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

interface FiltersProps {
  search: Record<string, string | undefined>;
  namespace: string | undefined;
  limit: number;
}

/**
 * The four filters, applied to the URL as they change, beside the shell's
 * namespace. Each takes any number of values (sent comma-separated, matching
 * any of them); choosing none is the Clear button in its list.
 *
 * A repository is chosen with its kind and namespace in one key, so the bar
 * has no separate kind or namespace field to keep in step with it.
 *
 * A change always resets `offset`: a page-3 window over the old filter is
 * meaningless under a new one, and leaving it would show an empty page that
 * looks like "no such snapshots".
 */
function Filters({ search, namespace, limit }: FiltersProps) {
  const navigate = useNavigate();
  // The URL is the state: each field reads it, and a change is applied at
  // once by navigating. Nothing is held locally, so the bar never disagrees
  // with the list under it — and it is not remounted per change, so a list
  // still open for another pick stays open.
  const current = {
    repository: repositoryEntries(search, namespace),
    policy: listParam(search.policy),
    origin: listParam(search.origin),
    phase: listParam(search.phase),
  };
  const apply = (key: keyof typeof current, values: readonly string[]) => {
    const chosen = { ...current, [key]: values };
    const next: Record<string, string | number> = {};
    // The namespace is the shell's scope, chosen in the sidebar's switcher;
    // the filters keep it.
    if (namespace !== undefined) next.namespace = namespace;
    for (const [name, list] of Object.entries(chosen)) {
      if (list.length > 0) next[name] = list.join(",");
    }
    if (limit !== DEFAULT_LIMIT) {
      next.limit = limit;
    }
    // The order a person chose survives a change of filter.
    if (search.sort !== undefined) next.sort = search.sort;
    void navigate({ to: "/snapshots", search: next });
  };
  const anyChosen = Object.values(current).some((list) => list.length > 0);
  // Clearing the filters is not clearing the view: the namespace is the
  // shell's, and the order and page size are the reader's own choices.
  const cleared: Record<string, string | number> = {};
  if (namespace !== undefined) cleared.namespace = namespace;
  if (limit !== DEFAULT_LIMIT) cleared.limit = limit;
  if (search.sort !== undefined) cleared.sort = search.sort;

  return (
    <form
      className="controls snapshot-filters"
      aria-label="Snapshot filters"
      onSubmit={(event) => {
        event.preventDefault();
      }}
    >
      <PolicyField
        id="snapshots-policy"
        label="Policy"
        value={current.policy}
        onChange={(values) => {
          apply("policy", values);
        }}
        emptyLabel="any"
      />
      <RepositoryField
        id="snapshots-repository"
        label="Repository"
        value={current.repository}
        onChange={(values) => {
          apply("repository", values);
        }}
        emptyLabel="any"
      />
      <PickerField
        id="snapshots-origin"
        label="Origin"
        multiple
        value={current.origin}
        onChange={(values) => {
          apply("origin", values);
        }}
        options={ORIGIN_FILTERS}
        emptyLabel="any"
      />
      <PickerField
        id="snapshots-phase"
        label="Phase"
        multiple
        value={current.phase}
        onChange={(values) => {
          apply("phase", values);
        }}
        options={PHASE_FILTERS}
        emptyLabel="any"
      />
      {anyChosen ? (
        <div className="controls__actions">
          <Link className="button button--quiet" to="/snapshots" search={cleared}>
            Clear all
          </Link>
        </div>
      ) : null}
    </form>
  );
}
