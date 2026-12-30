import { createFileRoute } from "@tanstack/react-router";
import { Database } from "lucide-react";
import { useState } from "react";

import { useRepositories } from "../api/hooks";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName, nameQuery } from "../components/nameFilter";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { RepositoryTable } from "../components/RepositoryTable";
import { StatusCards } from "../components/StatusCards";
import { HEALTH_ORDER, type HealthKey } from "../components/health";
import { filterByHealth, isHealthKey } from "../components/repository";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Repositories — every `Repository` and `ClusterRepository` the caller may
 * see, in one ledger.
 *
 * `?health=` is a live contract, not a nicety: the sidebar's failed count
 * links straight here with it (`StatusCards` → `RepositoriesFilter`), so this
 * route has to accept the key, filter on it, and — when the value is not one
 * of the six lamps — say so rather than 404 or quietly ignore it.
 *
 * The health chips sit in the toolbar beside the name filter: choosing a lamp
 * filters to it, choosing the lit one again clears it. Their counts are
 * always the whole scope's, never the filtered set's: chips whose numbers
 * moved with the filter could not be used to get back out of one.
 */
export interface RepositoriesSearch {
  /**
   * The lamp to filter to — kept as a plain `string`, not narrowed to
   * `HealthKey`, so a stale or hand-edited link keeps its value and can be
   * quoted back to the reader. `isHealthKey` is the gate on what actually
   * filters; the same split doctor's window controls use.
   */
  health?: string;
  /** The name filter (`components/nameFilter.ts`). */
  q?: string;
}

/** One `?health=` as the reader wrote it. */
function healthParam(value: unknown): string | undefined {
  if (typeof value === "string") {
    const text = value.trim();
    return text.length > 0 ? text : undefined;
  }
  // The router parses a bare number or `true` before this sees it; rendered
  // back as written so the message names the reader's own value.
  return typeof value === "number" || typeof value === "boolean" ? String(value) : undefined;
}

export const Route = createFileRoute("/repositories")({
  validateSearch: (search: Record<string, unknown>): RepositoriesSearch => {
    const health = healthParam(search.health);
    const q = nameQuery(search.q);
    return { ...(health !== undefined ? { health } : {}), ...(q !== undefined ? { q } : {}) };
  },
  component: Repositories,
});

function Repositories() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  // Re-read raw: the router hands the component the parsed value for a key
  // `validateSearch` dropped, so the declared `string` is not something render
  // may rely on (the same trap doctor's windows fell into).
  const search: Record<string, unknown> = Route.useSearch();
  const asked = healthParam(search.health);
  const health: HealthKey | undefined =
    asked !== undefined && isHealthKey(asked) ? asked : undefined;
  const unusable = asked !== undefined && health === undefined ? asked : undefined;
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q", "health"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);

  const repositories = useRepositories(namespace);
  const scope = namespace ?? "all namespaces";
  // Nothing once the read is refused: the chips go with the table.
  const all = visibleData(repositories) ?? [];
  const rows = filterByName(filterByHealth(all, health), query);

  return (
    <div className="page">
      <ListToolbar
        what="repositories"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      >
        {all.length > 0 ? (
          <StatusCards repositories={all} namespace={namespace} active={health} query={query} />
        ) : null}
      </ListToolbar>

      {unusable !== undefined ? (
        <p className="page__prose" role="status">
          Health <span className="mono">{unusable}</span> is not one of the six known values (
          {HEALTH_ORDER.join(", ")}), so nothing was filtered out.
        </p>
      ) : null}

      <section className="page__section" aria-label="Repositories">
        <QueryState
          query={repositories}
          what="repositories"
          rows={6}
          isEmpty={() => all.length === 0}
          empty={
            <EmptyState title={`No repositories in ${scope}`} icon={Database}>
              A repository is where backups are stored. <span className="mono">Repository</span> is
              namespaced and <span className="mono">ClusterRepository</span> is cluster-scoped; both
              are listed here. Create one and it appears.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="repositories" total={all.length} onClear={clear} />
            ) : (
              <RepositoryTable repositories={rows} now={now} toolsSlot={toolsSlot} />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}
