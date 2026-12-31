import { Trash2 } from "lucide-react";
import { type ReactNode, useState } from "react";

import { useDeleteSnapshot } from "../api/hooks";
import type { SnapshotRow } from "../api/types";
import { ActionPanel } from "./actions/ActionPanel";
import { RestoreDialog } from "./actions/RestoreDialog";
import { SnapshotNowDialog } from "./actions/SnapshotNowDialog";
import { useAtOpen } from "./actions/useAtOpen";
import { deletionConsequence, deletionPolicyLabel, snapshotPhaseLamp } from "./snapshot";
import { useCapabilityReason } from "./useCapabilityReason";

/**
 * The three things an operator does to a snapshot from this screen: restore
 * it, ask for another backup under the same policy, and ask for this one to
 * be deleted.
 *
 * All are the shared action shells (`actions/`): never hidden, judged in the
 * namespace of the object being written, confirmed before they run, and
 * answered by the server's own `ActionReceipt` with `note` intact. Two things
 * are specific to snapshots and both are about not destroying data by
 * accident.
 *
 * **Restore is `RestoreDialog`, opened on this snapshot.** It restores into
 * the snapshot's own namespace unless the reader chooses another, and still
 * asks what happens to the files already at the target. A snapshot that
 * recorded no kopia snapshot — one that failed, or is still running — holds
 * nothing to restore, so the control is refused with that reason rather than
 * offered and then failed by the operator.
 *
 * **The delete confirmation names what happens to the kopia snapshot, not to
 * the resource.** Deleting the `Snapshot` is reversible in the sense that
 * matters — you can scan the catalog and find the backup again — *unless*
 * `deletionPolicy` is `Delete`, in which case the finalizer removes the kopia
 * manifest and the restore point is gone. An absent policy is not filled in
 * with a default: `deletionConsequence` reports that the operator decides and
 * names both outcomes (addenda item 19).
 *
 * **The delete is *requested*.** `DELETE …/snapshots/{ns}/{name}` answers 202.
 * The receipt's re-read races the controller and usually misses a
 * mass-deletion breaker hold (`crates/ui/src/actions/handlers.rs`: "a present note
 * is trustworthy; its absence is not evidence"), so the confirmation says to
 * check the snapshot's conditions rather than promising the answer will say.
 *
 * **Snapshot now is `SnapshotNowDialog`**, with no repositories: a row does not
 * carry them, so the full fan-out runs, exactly as a scheduled slot would.
 */
export interface SnapshotActionsProps {
  row: SnapshotRow;
  /** More controls for the end of the bar — the drawer's "Browse files". */
  extra?: ReactNode;
}

/** Which confirmation is open. */
type ActionId = "restore" | "snapshot-now" | "delete";

/** Why this snapshot cannot be restored from, or `undefined` when it can. */
function restoreBlocker(row: SnapshotRow): string | undefined {
  const id = row.kopiaSnapshotId;
  if (id !== null && id !== undefined && id.length > 0) return undefined;
  return `${row.name} is ${snapshotPhaseLamp(row.phase).word} and recorded no kopia snapshot, so there is nothing to restore from it.`;
}

export function SnapshotActions({ row, extra }: SnapshotActionsProps) {
  const remove = useDeleteSnapshot();
  const [open, setOpen] = useState<ActionId | null>(null);
  // Only one question is open at a time.
  const openChange = (id: ActionId) => (next: boolean) => {
    setOpen((was) => (next ? id : was === id ? null : was));
  };

  const policy = row.policy;
  const hasPolicy = policy !== null && policy !== undefined && policy.length > 0;

  // The delete patches this resource, so it is judged in the snapshot's own
  // namespace (addenda item 17).
  const deleteReason = useCapabilityReason(row.namespace, "deleteSnapshots");
  const noPolicy = hasPolicy
    ? undefined
    : `${row.name} names no SnapshotPolicy, so there is no recipe to run again. A discovered or hand-written snapshot has no policy to snapshot under.`;

  const consequence = deletionConsequence(row.deletionPolicy);
  // What deleting it does is read live, so the panel always states the truth —
  // but the reader agreed to what it said when they opened it. If that has
  // changed since (a deletion policy edited from Retain to Delete), the
  // confirm is held until they close it and read it again (`useAtOpen`).
  const agreed = useAtOpen(open === "delete", consequence.text);
  const moved =
    agreed !== undefined && agreed !== consequence.text
      ? "What deleting this snapshot does changed while this was open. Close this, then open it again and read it before confirming."
      : undefined;

  return (
    <div className="action-bar">
      <RestoreDialog
        snapshot={{ namespace: row.namespace, name: row.name }}
        disabledReason={restoreBlocker(row)}
        presentation="popover"
        open={open === "restore"}
        onOpenChange={openChange("restore")}
      />
      <SnapshotNowDialog
        namespace={row.namespace}
        policy={hasPolicy ? policy : ""}
        disabledReason={noPolicy}
        open={open === "snapshot-now" && hasPolicy}
        onOpenChange={openChange("snapshot-now")}
      />
      <ActionPanel
        label="Delete"
        icon={Trash2}
        variant="danger"
        disabledReason={deleteReason}
        confirmLabel="Request deletion"
        confirmVariant="danger"
        blockedReason={moved}
        running={remove.isPending}
        onConfirm={() => {
          remove.mutate({ namespace: row.namespace, name: row.name });
        }}
        open={open === "delete"}
        onOpenChange={openChange("delete")}
      >
        <p>
          This requests deletion of the <span className="mono">Snapshot</span> resource{" "}
          <span className="mono">
            {row.namespace}/{row.name}
          </span>
          . Its deletion policy is{" "}
          <span className="mono">{deletionPolicyLabel(row.deletionPolicy)}</span>.
        </p>
        <p data-consequence={consequence.known ? "known" : "unknown"}>
          {consequence.destroys ? <strong>{consequence.text}</strong> : consequence.text}
        </p>
        {row.pinned ? (
          <p>The kopia manifest is pinned. A pin stops pruning, not this deletion.</p>
        ) : null}
        <p>
          The deletion is <em>requested</em>, not done: the repository&apos;s mass-deletion breaker
          can hold it, and the answer may not say so. To be sure, check the snapshot&apos;s
          conditions.
        </p>
      </ActionPanel>
      {extra}
    </div>
  );
}
