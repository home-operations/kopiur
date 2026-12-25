import { PauseCircle, PlayCircle } from "lucide-react";
import type { ReactNode } from "react";

import { useSuspend } from "../../api/hooks";
import { ActionPanel } from "./ActionPanel";
import { useRefusal } from "./reason";
import { type SuspendableKind, suspendReviewNamespace, suspendable } from "./suspendable";
import { useAtOpen, useOpenState } from "./useAtOpen";

/**
 * Suspend or resume one object.
 *
 * The value is explicit, never a toggle of whatever the page last read: the
 * body carries `suspend: true` or `suspend: false` (the handler's own words —
 * "two people clicking at once converge instead of undoing each other"), and
 * a flip that asks for the value already in place writes nothing and says so
 * in the receipt's `note`.
 *
 * Everything kind-specific comes from `suspendable.ts`: the token the body
 * sends, the `/me` flag the control is judged against, the namespace that
 * review is asked about, and the spec path the confirmation quotes.
 *
 * The same goes for the question itself. What the panel offers is captured
 * when it opens and does not follow the list being re-read under it: an open
 * "Suspend" never becomes a "Resume". If the object reaches the asked-for
 * state on its own meanwhile, the panel says so and the confirm is held.
 *
 * `200`, not `202` — the patch is the whole action and it is done when the
 * request returns. That is why this is the one control here whose receipt may
 * honestly be read as an outcome.
 */
export interface SuspendToggleProps {
  kind: SuspendableKind;
  name: string;
  /** The object's own namespace; omitted for a cluster-scoped kind. */
  namespace?: string | undefined;
  /** Its current `spec.suspend` — what the button offers the opposite of. */
  suspended: boolean;
  /**
   * What stops while this object is suspended, in one clause, e.g. "no
   * schedule will fire it". Rendered inside the confirmation's sentence.
   */
  consequence: ReactNode;
  /**
   * Set when this toggle sits inside a `.ledger-scroll`, which suppresses
   * `ActionButton`'s floating tooltip — the refusal then also appears as a
   * short word in the cell. See `reason.ts`.
   */
  inLedger?: boolean | undefined;
  /** For the popover: which edge of the trigger it lines up with. */
  align?: "start" | "end" | undefined;
  /** For the popover: `fixed` inside a box that clips, such as a table. */
  strategy?: "absolute" | "fixed" | undefined;
  /** Controlled open state, for a bar that allows one open question at a time. */
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
}

export function SuspendToggle({
  kind,
  name,
  namespace,
  suspended,
  consequence,
  inLedger = false,
  align,
  strategy,
  open,
  onOpenChange,
}: SuspendToggleProps) {
  const meta = suspendable(kind);
  const suspend = useSuspend();
  const refusal = useRefusal(suspendReviewNamespace(kind, namespace), meta.capability);
  const reason = refusal?.full;

  // A cluster-scoped kind has no namespace, whatever the page's scope is: the
  // body must not carry one, the review must not be asked about one, and the
  // confirmation must not claim the object lives in one.
  const scope =
    meta.namespaced && namespace !== undefined && namespace.length > 0 ? namespace : undefined;

  // What this panel offers is fixed when it opens (`useAtOpen`): the list
  // under it is re-read every few seconds, and a question that followed the
  // live value would turn from "Suspend" into "Resume" under the reader's
  // cursor. `target` is the value `spec.suspend` is to be given.
  const [isOpen, setOpen] = useOpenState(open, onOpenChange);
  const target = useAtOpen(isOpen, !suspended) ?? !suspended;
  const resuming = !target;
  // Someone (or something) already did it while the question was open.
  const done = isOpen && suspended === target;
  const label = resuming ? "Resume" : "Suspend";
  const already = `${name} is already ${target ? "suspended" : "running"}: it changed while this was open, so there is nothing left to do. Close this.`;

  return (
    <ActionPanel
      label={label}
      icon={resuming ? PlayCircle : PauseCircle}
      // Resuming starts backups again; suspending stops them. Only one of the
      // two is the destructive direction.
      variant={resuming ? "default" : "danger"}
      disabledReason={reason}
      shortReason={inLedger ? refusal?.short : undefined}
      confirmLabel={`${label} ${name}`}
      blockedReason={done ? already : undefined}
      running={suspend.isPending}
      onConfirm={() => {
        suspend.mutate({
          kind,
          name,
          suspend: target,
          ...(scope !== undefined ? { namespace: scope } : {}),
        });
      }}
      open={isOpen}
      onOpenChange={setOpen}
      align={align}
      strategy={strategy}
    >
      {done ? <p role="status">{already}</p> : null}
      <p>
        This sets <span className="mono">{meta.path}</span> to{" "}
        <span className="mono">{target ? "true" : "false"}</span> on the {meta.crd}{" "}
        <span className="mono">{name}</span>
        {scope !== undefined ? (
          <>
            {" "}
            in <span className="mono">{scope}</span>
          </>
        ) : null}
        .
      </p>
      {resuming ? (
        <p>Work resumes at the next slot. Missed windows are not caught up.</p>
      ) : (
        <p>
          While it is suspended, {consequence}. Missed windows are not made up; existing data is
          untouched.
        </p>
      )}
    </ActionPanel>
  );
}
