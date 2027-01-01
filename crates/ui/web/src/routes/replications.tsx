import { createFileRoute } from "@tanstack/react-router";
import { ArrowLeftRight } from "lucide-react";
import { useState } from "react";

import { useReplications } from "../api/hooks";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName } from "../components/nameFilter";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { ReplicationTable } from "../components/ReplicationTable";
import { replicationRows } from "../components/replication";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Replications — every copy out of a repository, of either kind, in one
 * ledger.
 *
 * `RepositoryReplication` syncs a repository's blobs to a bare backend;
 * `SnapshotReplication` migrates selected snapshots between repository CRs.
 * The API keeps them apart because their rows genuinely differ, but the
 * operator's question — "is anything falling behind?" — is one question, so
 * they are read together here and the kind survives as the label strip's
 * KIND.
 */
export const Route = createFileRoute("/replications")({
  component: Replications,
});

function Replications() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  const replications = useReplications(namespace);
  const scope = namespace ?? "all namespaces";
  const view = visibleData(replications);
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const all = view === undefined ? [] : replicationRows(view);
  const rows = filterByName(all, query);

  return (
    <div className="page">
      <ListToolbar
        what="replications"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      />

      <section className="page__section" aria-label="Replications">
        <QueryState
          query={replications}
          what="replications"
          rows={5}
          isEmpty={() => all.length === 0}
          empty={
            <EmptyState title={`No replications in ${scope}`} icon={ArrowLeftRight}>
              Nothing is copying a repository elsewhere. A{" "}
              <span className="mono">RepositoryReplication</span> syncs a repository&apos;s blobs to
              a second backend; a <span className="mono">SnapshotReplication</span> copies selected
              snapshots into another repository. Each runs on its own cron. Create one to keep a
              second copy of your backups. A repository behind a kopia server cannot be replicated:
              ask the server&apos;s owner whether its storage is copied.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="replications" total={all.length} onClear={clear} />
            ) : (
              <ReplicationTable rows={rows} now={now} toolsSlot={toolsSlot} />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}
