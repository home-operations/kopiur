import { FolderSearch, Wrench } from "lucide-react";
import { useState } from "react";

import { useScanCatalog } from "../api/hooks";
import type { RepositoryDetail as RepositoryDetailData } from "../api/types";
import { ActionPanel } from "./actions/ActionPanel";
import { useRefusal } from "./actions/reason";
import { RunDialog } from "./actions/RunDialog";
import { suspendable, suspendReviewNamespace } from "./actions/suspendable";
import { SuspendToggle } from "./actions/SuspendToggle";
import { kopiaServer, repositorySuspendKind } from "./repository";

/**
 * The three things an operator does to a repository from this screen:
 * suspend or resume it, ask for a maintenance run, and rescan its catalog.
 *
 * All three are the shared action shells (`actions/`), so they keep the
 * console's action rules without restating them: never hidden, refused and
 * blocked told apart, ids from `useId`, confirmed before they run, answered by
 * the server's `ActionReceipt` in a toast.
 *
 * **Judged in the right namespace.** `/me`'s flags are answers *for a
 * namespace* (addenda item 17). Suspend and scan write the repository, so they
 * are asked about its own namespace — none at all for a `ClusterRepository`,
 * whose review is cluster-scoped. A maintenance run patches the `Maintenance`
 * resource, which may live elsewhere (a `ClusterRepository`'s lives in the
 * operator's namespace); `RunDialog` asks about that one.
 *
 * At most one confirmation is open at a time: being asked two questions at
 * once is how the wrong one gets answered.
 */
export interface RepositoryActionsProps {
  detail: RepositoryDetailData;
}

/** Which confirmation is open. */
type ActionId = "suspend" | "maintenance" | "scan";

/**
 * What suspending a repository holds, from the CRD contract
 * (`crates/api/src/repository.rs`, `spec.suspend`: "Pause ALL new work").
 */
const SUSPEND_CONSEQUENCE =
  "no new work runs against it: backups, restores, maintenance, replication, seeding and verification are all held until it is resumed";

/** The same behind a kopia server, where the rest does not run in the first place. */
const SUSPEND_CONSEQUENCE_BEHIND_SERVER =
  "no new work runs against it: backups, restores and verification are all held until it is resumed";

export function RepositoryActions({ detail }: RepositoryActionsProps) {
  const { summary, maintenance } = detail;
  const behindServer = kopiaServer(summary.access) !== null;
  const scan = useScanCatalog();
  const [open, setOpen] = useState<ActionId | null>(null);
  const openChange = (id: ActionId) => (next: boolean) => {
    setOpen((was) => (next ? id : was === id ? null : was));
  };

  const kind = repositorySuspendKind(summary);
  const meta = suspendable(kind);
  const ownNamespace =
    summary.namespace !== null && summary.namespace !== undefined && summary.namespace.length > 0
      ? summary.namespace
      : undefined;
  // A cluster-scoped kind carries no namespace in its body, and its review is
  // asked with none.
  const bodyNamespace = meta.namespaced ? ownNamespace : undefined;
  const scanRefusal = useRefusal(suspendReviewNamespace(kind, ownNamespace), meta.capability);

  return (
    <div className="action-bar">
      <SuspendToggle
        kind={kind}
        name={summary.name}
        namespace={ownNamespace}
        suspended={summary.suspended}
        consequence={behindServer ? SUSPEND_CONSEQUENCE_BEHIND_SERVER : SUSPEND_CONSEQUENCE}
        open={open === "suspend"}
        onOpenChange={openChange("suspend")}
      />
      {!behindServer && maintenance !== null && maintenance !== undefined ? (
        <RunDialog
          target={{
            kind: "maintenance",
            namespace: maintenance.namespace,
            name: maintenance.name,
            repository:
              ownNamespace !== undefined
                ? `${summary.kind}/${ownNamespace}/${summary.name}`
                : `${summary.kind}/${summary.name}`,
          }}
          open={open === "maintenance"}
          onOpenChange={openChange("maintenance")}
        />
      ) : (
        // Nothing to stamp a run request on: the control stays, refused, so
        // the reader learns why there is no maintenance to ask for.
        <ActionPanel
          label="Run maintenance"
          icon={Wrench}
          disabledReason={
            behindServer
              ? `${summary.name} is behind a kopia server, whose owner runs maintenance.`
              : `No Maintenance resource governs ${summary.name}. Check that its spec.maintenance is not disabled.`
          }
          confirmLabel="Request the run"
          running={false}
          onConfirm={() => undefined}
        >
          {null}
        </ActionPanel>
      )}
      <ActionPanel
        label="Scan catalog"
        icon={FolderSearch}
        disabledReason={scanRefusal?.full}
        confirmLabel="Request a scan"
        running={scan.isPending}
        onConfirm={() => {
          scan.mutate({
            kind: summary.kindPath,
            name: summary.name,
            ...(bodyNamespace !== undefined ? { namespace: bodyNamespace } : {}),
          });
        }}
        open={open === "scan"}
        onOpenChange={openChange("scan")}
      >
        <p>
          A scan adds every snapshot{" "}
          {behindServer ? "the kopia server shows this login" : "in the kopia repository"} as a{" "}
          <span className="mono">Snapshot</span> resource, including ones from another cluster.
          Discovered snapshots use <span className="mono">deletionPolicy: Retain</span>, so kopiur
          never deletes them.
        </p>
      </ActionPanel>
    </div>
  );
}
