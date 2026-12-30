import { createFileRoute } from "@tanstack/react-router";
import { ArchiveRestore } from "lucide-react";
import { useState } from "react";

import { useRestores } from "../api/hooks";
import { CreateRestore } from "../components/CreateRestore";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName } from "../components/nameFilter";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { RestoreTable } from "../components/RestoreTable";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Restores — every `Restore` in scope, newest first as the server sends them,
 * and the button that creates one.
 *
 * # The create control is offered in every scope
 *
 * The ledger is happy cluster-wide: it reads whatever the caller may see. A
 * restore, though, is *created* somewhere — it writes into a claim its mover
 * Job can mount, and that Job runs where the `Restore` is. Scoped to a
 * namespace, the page creates there. Under "all namespaces" the control is
 * still offered and the dialog asks for the namespace as its first question
 * (`CreateRestore`), rather than the page sending the reader to the sidebar
 * to pick a scope before they may start.
 */
export const Route = createFileRoute("/restores")({
  component: Restores,
});

function Restores() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  const restores = useRestores(namespace);
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const scope = namespace ?? "all namespaces";
  // Nothing once the read is refused (`readState.ts`). The order is the
  // server's — newest first — and the name filter keeps it.
  const all = visibleData(restores) ?? [];
  const rows = filterByName(all, query);

  return (
    <div className="page">
      <ListToolbar
        what="restores"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
        action={<CreateRestore namespace={namespace} />}
      />

      <section className="page__section" aria-label="Restores">
        <QueryState
          query={restores}
          what="restores"
          rows={6}
          isEmpty={(data) => data.length === 0}
          empty={
            <EmptyState title={`No restores in ${scope}`} icon={ArchiveRestore}>
              Nothing has been restored here. A <span className="mono">Restore</span> names a
              snapshot and the claim to write it into; its source is fixed when it is created.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="restores" total={all.length} onClear={clear} />
            ) : (
              <RestoreTable restores={rows} now={now} toolsSlot={toolsSlot} />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}
