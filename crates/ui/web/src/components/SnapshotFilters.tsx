import { Link, useNavigate } from "@tanstack/react-router";
import { useState } from "react";

import { NameFilter } from "./NameFilter";
import { PickerField } from "./PickerField";
import { PolicyField, RepositoryField } from "./ResourceFields";
import { ORIGIN_FILTERS, PHASE_FILTERS } from "./snapshot";
import { DEFAULT_LIMIT, listParam, repositoryEntries } from "./snapshotSearch";
import { useNameQuery } from "./useNameQuery";

/** How long typing in the name filter pauses before the server is asked. */
const NAME_DELAY_MS = 300;

export interface SnapshotFiltersProps {
  search: Record<string, string | undefined>;
  namespace: string | undefined;
  limit: number;
}

/**
 * The name search and the four filters, applied to the URL as they change,
 * beside the shell's namespace. Each takes any number of values (sent comma-separated, matching
 * any of them); choosing none is the Clear button in its list.
 *
 * A repository is chosen with its kind and namespace in one key, so the bar
 * has no separate kind or namespace field to keep in step with it.
 *
 * A change always resets `offset`: a page-3 window over the old filter is
 * meaningless under a new one, and leaving it would show an empty page that
 * looks like "no such snapshots".
 */
export function SnapshotFilters({ search, namespace, limit }: SnapshotFiltersProps) {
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
    // The order a person chose survives a change of filter, and so does the
    // name they searched for.
    if (search.sort !== undefined) next.sort = search.sort;
    if (search.q !== undefined) next.q = search.q;
    void navigate({ to: "/snapshots", search: next });
  };
  // Clearing the filters is not clearing the view: the namespace is the
  // shell's, and the order and page size are the reader's own choices.
  const cleared: Record<string, string | number> = {};
  if (namespace !== undefined) cleared.namespace = namespace;
  if (limit !== DEFAULT_LIMIT) cleared.limit = limit;
  if (search.sort !== undefined) cleared.sort = search.sort;

  // The name search: applied once typing pauses, from the first page, to the
  // page as it is when it fires — every other filter, the namespace and an
  // open drawer are whatever the URL says then (`useNameQuery`).
  const [, applyName] = useNameQuery();
  // "Clear all" also drops a name still being typed: the field is remounted,
  // which takes its waiting change with it.
  const [clears, setClears] = useState(0);
  const anyChosen =
    search.q !== undefined || Object.values(current).some((list) => list.length > 0);
  return (
    <form
      className="controls snapshot-filters"
      aria-label="Snapshot filters"
      onSubmit={(event) => {
        event.preventDefault();
      }}
    >
      <NameFilter
        key={clears}
        what="snapshots"
        value={search.q}
        onChange={applyName}
        delay={NAME_DELAY_MS}
      />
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
          <Link
            className="button button--quiet"
            to="/snapshots"
            search={cleared}
            onClick={() => {
              setClears(clears + 1);
            }}
          >
            Clear all
          </Link>
        </div>
      ) : null}
    </form>
  );
}
