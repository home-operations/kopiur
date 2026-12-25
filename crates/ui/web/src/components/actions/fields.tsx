import { type ReactNode, useId } from "react";

/**
 * The form controls every action dialog shares: a labelled text input, one
 * radio with its consequence beside it, and the snapshot pin question.
 *
 * One home, so a confirmation's controls cannot drift apart between the
 * dialogs that ask them (the design system's "Choice" composite: each answer
 * is the consequence in prose naming the wire field, and neither starts
 * selected).
 */

/** One labelled text input, at the console's control size. */
export function Field({
  id,
  label,
  value,
  set,
  placeholder,
  problem,
}: {
  id: string;
  label: string;
  value: string;
  set: (value: string) => void;
  placeholder?: string | undefined;
  /** What is wrong with what was typed; marks the input invalid and says so under it. */
  problem?: string | undefined;
}) {
  const invalid = problem !== undefined && problem.length > 0;
  return (
    <div className="controls__field">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        className="controls__input"
        value={value}
        placeholder={placeholder}
        aria-invalid={invalid ? "true" : undefined}
        aria-describedby={invalid ? `${id}-problem` : undefined}
        onChange={(event) => {
          set(event.target.value);
        }}
      />
      {invalid ? (
        <span className="controls__hint" data-invalid="true" id={`${id}-problem`}>
          {problem}
        </span>
      ) : null}
    </div>
  );
}

/** One radio in an `action__choice` group, with its consequence beside it. */
export function Radio({
  id,
  group,
  checked,
  onPick,
  danger = false,
  children,
}: {
  id: string;
  group: string;
  checked: boolean;
  onPick: () => void;
  /** The answer that destroys data: set off by the failed lamp's rule. */
  danger?: boolean;
  children: ReactNode;
}) {
  return (
    <label htmlFor={id} data-danger={danger ? "true" : undefined}>
      <input type="radio" id={id} name={group} checked={checked} onChange={onPick} />
      <span>{children}</span>
    </label>
  );
}

/** The pin question's three states: unanswered, and the two answers. */
export type PinAnswer = "" | "prune" | "pin";

/**
 * Whether a new snapshot may be pruned: `SnapshotNowBody.pin`.
 *
 * An unanswered pair of radios, never a default — a pin is permanent, so the
 * caller blocks its confirm until one is chosen. Neither answer is marked
 * destructive: pinning keeps data, it does not destroy it, and the failed
 * lamp's rule is reserved for the answer that does.
 */
export function PinChoice({
  value,
  onChange,
  idBase,
}: {
  value: PinAnswer;
  onChange: (value: PinAnswer) => void;
  /** Prefix for the radios' ids; defaults to a fresh `useId()`. */
  idBase?: string | undefined;
}) {
  const ownId = useId();
  const base = idBase ?? ownId;
  return (
    <fieldset className="action__choice">
      <legend>Retention</legend>
      <Radio
        id={`${base}-prune`}
        group={`${base}-pin`}
        checked={value === "prune"}
        onPick={() => {
          onChange("prune");
        }}
      >
        Prune it under the policy&apos;s retention, like any other snapshot (
        <span className="mono">spec.pin</span> unset).
      </Radio>
      <Radio
        id={`${base}-pin`}
        group={`${base}-pin`}
        checked={value === "pin"}
        onPick={() => {
          onChange("pin");
        }}
      >
        Pin it: <strong>permanently</strong> exempt from GFS pruning. Retention never removes it; it
        stays in the repository until someone unpins or deletes it (
        <span className="mono">spec.pin: true</span>).
      </Radio>
    </fieldset>
  );
}
