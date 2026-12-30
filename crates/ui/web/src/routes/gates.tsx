import { Link, createFileRoute } from "@tanstack/react-router";
import { ShieldAlert } from "lucide-react";
import { useState } from "react";

import { useGates } from "../api/hooks";
import { EmptyState } from "../components/EmptyState";
import { GateList } from "../components/GateList";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { matchesName } from "../components/nameFilter";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";

/**
 * Gates — the operator's registry of structural gates, so a parked object
 * can be explained in the operator's own words, including a gate this
 * bundle has never seen fire. Reached from the doctor page; not a rail
 * section. The registry is a compile-time constant on the server, so it is
 * cached for five minutes and never 403s today (addenda item 23) — the
 * states are still all wired so the route degrades like every other read.
 */
export const Route = createFileRoute("/gates")({
  component: Gates,
});

function Gates() {
  const namespace = useCurrentNamespace();
  const gates = useGates();
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  // Nothing once the read is refused (`readState.ts`).
  const all = visibleData(gates) ?? [];
  // A gate is named by its condition and its reason, so both are searched.
  const rows = all.filter((gate) =>
    matchesName(query, { name: gate.condition, namespace: gate.reason }),
  );

  return (
    <div className="page">
      <ListToolbar
        what="gates"
        by="condition or reason"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      />

      <section className="page__section" aria-label="Structural gates">
        <QueryState
          query={gates}
          what="the gate registry"
          rows={8}
          isEmpty={(data) => data.length === 0}
          empty={
            <EmptyState title="No gates registered" icon={ShieldAlert}>
              The server returned no gates. Every gate the operator can raise would be listed here.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches
                what="gates"
                total={all.length}
                onClear={clear}
                matched="conditions and reasons"
              />
            ) : (
              <GateList gates={rows} toolsSlot={toolsSlot} />
            )
          }
        </QueryState>
      </section>

      <p className="page__section-note">
        A gate is a condition that holds an object until someone acts; it never self-heals. Each
        blocks on the status shown. The{" "}
        <Link to="/doctor" search={namespace !== undefined ? { namespace } : {}}>
          doctor report
        </Link>{" "}
        names any object a gate is holding now.
      </p>
    </div>
  );
}
