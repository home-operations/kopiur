import { Link, createFileRoute } from "@tanstack/react-router";
import { Wrench } from "lucide-react";
import { useState } from "react";

import { useMaintenance } from "../api/hooks";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName } from "../components/nameFilter";
import { MaintenanceTable } from "../components/MaintenanceTable";
import { RunDialog } from "../components/actions/RunDialog";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Maintenance — every `Maintenance` resource, its two run tracks, and the
 * control that asks for another run now.
 *
 * # The namespace that decides the grant is this object's
 *
 * A `Maintenance` need not live where the repository it governs does: a
 * `ClusterRepository`'s is placed in `spec.maintenance.namespace` or else in
 * the operator's own namespace. `patchMaintenances` is therefore reviewed for
 * the **row's** namespace, not for the page's scope and not for the
 * repository's (addenda item 17) — which is also why each row asks `/me`
 * separately and TanStack collapses the repeats.
 *
 * # Why this page matters even when everything is green
 *
 * Without maintenance, kopia's indexes are never compacted and content
 * nothing references is never dropped, so a repository grows without bound
 * while every backup on it succeeds. A repository with no `Maintenance` at
 * all is the failure this page exists to make visible, which is why the empty
 * state says so rather than reading as "nothing to do".
 */
export const Route = createFileRoute("/maintenance")({
  component: Maintenance,
});

/** `namespace/name` of the row whose confirmation is open. */
type OpenRow = string | null;

function Maintenance() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  const maintenance = useMaintenance(namespace);
  const [open, setOpen] = useState<OpenRow>(null);
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const scope = namespace ?? "all namespaces";
  // Nothing once the read is refused (`readState.ts`).
  const all = visibleData(maintenance) ?? [];
  const rows = filterByName(all, query);
  const search = namespace !== undefined ? { namespace } : {};

  return (
    <div className="page">
      <ListToolbar
        what="maintenance"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      />

      <section className="page__section" aria-label="Maintenance">
        <QueryState
          query={maintenance}
          what="maintenance"
          rows={6}
          isEmpty={(data) => data.length === 0}
          empty={
            <EmptyState
              title={`No maintenance in ${scope}`}
              icon={Wrench}
              action={
                <Link className="button" to="/repositories" search={search}>
                  Repositories
                </Link>
              }
            >
              Maintenance keeps a kopia repository from growing without bound: quick runs compact
              indexes and are cheap, full runs also reclaim unused space and are slow. Each
              repository gets one by default, so an empty page usually means there are no
              repositories here, or one has disabled <span className="mono">spec.maintenance</span>.
              A repository behind a kopia server never gets one: the server&apos;s owner runs its
              maintenance.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="maintenance" total={all.length} onClear={clear} />
            ) : (
              <MaintenanceTable
                now={now}
                rows={rows}
                toolsSlot={toolsSlot}
                renderAction={(row) => {
                  const id = `${row.namespace}/${row.name}`;
                  return (
                    <RunDialog
                      target={{
                        kind: "maintenance",
                        namespace: row.namespace,
                        name: row.name,
                        repository: row.repository,
                      }}
                      labelSuffix={row.repository}
                      shortLabel="Run"
                      inLedger
                      align="end"
                      strategy="fixed"
                      open={open === id}
                      onOpenChange={(next) => {
                        // A close from one row must not undo another row opening.
                        setOpen((current) => (next ? id : current === id ? null : current));
                      }}
                    />
                  );
                }}
              />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}
