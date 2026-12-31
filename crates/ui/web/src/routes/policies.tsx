import { createFileRoute } from "@tanstack/react-router";
import { ScrollText } from "lucide-react";
import { useState } from "react";

import { usePolicies } from "../api/hooks";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName } from "../components/nameFilter";
import { PolicyTable } from "../components/PolicyTable";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Policies — every `SnapshotPolicy` the caller may see.
 *
 * A policy is the **recipe**: what to back up, where to write it, how long to
 * keep it. It is deliberately not the invocation (`Snapshot`) or the clock
 * (`SnapshotSchedule`), and the three screens stay separate for the same
 * reason the CRDs do — a recipe that has never run and a recipe that runs
 * nightly look identical in their spec, and only the ledger's "last snapshot"
 * column tells them apart.
 *
 * There is no health strip here. `RepositorySummary` carries a `Health` the
 * operator computed; `PolicyRow` carries no phase, no condition and no lamp,
 * so this page reports facts rather than deriving a verdict the operator
 * never published (`components/policy.ts`).
 */
export const Route = createFileRoute("/policies")({
  component: Policies,
});

function Policies() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  const policies = usePolicies(namespace);
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const scope = namespace ?? "all namespaces";
  // Nothing once the read is refused (`readState.ts`).
  const all = visibleData(policies) ?? [];
  const rows = filterByName(all, query);

  return (
    <div className="page">
      <ListToolbar
        what="policies"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      />

      <section className="page__section" aria-label="Policies">
        <QueryState
          query={policies}
          what="policies"
          rows={6}
          isEmpty={(data) => data.length === 0}
          empty={
            <EmptyState title={`No policies in ${scope}`} icon={ScrollText}>
              A <span className="mono">SnapshotPolicy</span> says what to back up, which repository
              to write it into and how long to keep it. A{" "}
              <span className="mono">SnapshotSchedule</span> runs it on a cron, or start a snapshot
              from the policy itself. Create one and it appears here.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="policies" total={all.length} onClear={clear} />
            ) : (
              <PolicyTable policies={rows} now={now} toolsSlot={toolsSlot} />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}
