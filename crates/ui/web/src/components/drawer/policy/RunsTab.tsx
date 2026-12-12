import { Hand, History } from "lucide-react";

import type { PolicyRow, TriggerView } from "../../../api/types";
import { Facts, type Fact } from "../../Facts";
import { Finding } from "../../Finding";
import { LampBadge } from "../../HealthBadge";
import { healthLamp } from "../../health";
import { ObjectRef } from "../../ObjectRef";
import {
  NO_COMPLETED_RUN,
  TRIGGER_RETRY_FIX,
  lastRun,
  lastRunFailure,
  lastRunLamp,
  readinessText,
  triggerFailedInForce,
  triggerFailure,
  triggerPhaseLamp,
  triggerStanding,
} from "../../runOutcome";
import { DrawerSection, Instant } from "../DrawerSection";

/**
 * How the policy's runs went: the operator's verdict on the newest completed
 * one, what `Ready` waits on, and the GitOps manual trigger.
 */
export function RunsTab({ row, now }: { row: PolicyRow; now: Date }) {
  const outcome = lastRun(row);
  const lamp = lastRunLamp(outcome);
  const facts: Fact[] = [
    {
      term: "Last run",
      value: lamp !== null ? <LampBadge lamp={lamp} /> : NO_COMPLETED_RUN,
    },
  ];
  if (outcome === "failed") facts.push({ term: "Failure", value: lastRunFailure(row) });
  facts.push({ term: "Readiness", value: readinessText(row.readinessMode) });
  return (
    <>
      <DrawerSection title="Last run" icon={History}>
        <Facts label="Last run" facts={facts} />
        <p className="page__section-note">
          The <span className="mono">LastRunSucceeded</span> condition: true when the latest run of
          every source and repository succeeded. <span className="mono">spec.readiness.mode</span>{" "}
          decides whether <span className="mono">Ready</span> waits on it.
        </p>
      </DrawerSection>
      <DrawerSection title="Manual trigger" icon={Hand}>
        <Trigger trigger={row.trigger} namespace={row.namespace} now={now} />
      </DrawerSection>
    </>
  );
}

function Trigger({
  trigger,
  namespace,
  now,
}: {
  trigger: TriggerView | null | undefined;
  namespace: string;
  now: Date;
}) {
  if (trigger === null || trigger === undefined) {
    return (
      <p className="page__section-note">
        No manual trigger. Set <span className="mono">spec.trigger.manual</span> to a new token to
        run this policy once, outside its schedules.
      </p>
    );
  }
  const { requested, observed } = trigger;
  const facts: Fact[] = [
    {
      term: "Token",
      value:
        requested !== null && requested !== undefined && requested.length > 0 ? (
          <span className="mono">{requested}</span>
        ) : (
          "none — spec.trigger.manual is not set"
        ),
    },
  ];
  // The recorded token is its own fact only while it differs from the asked one.
  if (observed !== null && observed !== undefined && !trigger.inForce) {
    facts.push({ term: "Recorded token", value: <span className="mono">{observed}</span> });
  }
  facts.push(
    { term: "Phase", value: <LampBadge lamp={triggerPhaseLamp(trigger.phase)} /> },
    { term: "In force", value: triggerStanding(trigger) },
  );
  if (trigger.reason !== null && trigger.reason !== undefined && trigger.reason.length > 0) {
    facts.push({ term: "Reason", value: trigger.reason });
  }
  if (trigger.snapshots.length > 0) {
    facts.push({
      term: "Snapshots",
      value: (
        <ul className="ref-list" aria-label="Snapshots the trigger created">
          {trigger.snapshots.map((name) => (
            <li key={name}>
              <ObjectRef
                kind="snapshot"
                name={name}
                namespace={namespace}
                contextNamespace={namespace}
              />
            </li>
          ))}
        </ul>
      ),
    });
  }
  if (trigger.requestedAt !== null && trigger.requestedAt !== undefined) {
    facts.push({ term: "Observed", value: <Instant at={trigger.requestedAt} now={now} /> });
  }
  if (trigger.completedAt !== null && trigger.completedAt !== undefined) {
    facts.push({ term: "Completed", value: <Instant at={trigger.completedAt} now={now} /> });
  }
  return (
    <>
      <Facts label="Manual trigger" facts={facts} />
      {trigger.phase !== "failed" ? null : triggerFailedInForce(trigger) ? (
        <p className="page__section-note">
          A failed trigger is not retried. Change <span className="mono">spec.trigger.manual</span>{" "}
          to retry.
        </p>
      ) : (
        // History: the spec no longer asks for this token, so there is nothing to act on.
        <p className="page__section-note">
          This token failed; a newer token or removing the trigger superseded it.
        </p>
      )}
    </>
  );
}

/**
 * A failed trigger the spec still asks for, at the top of the drawer: it will
 * not run again until the token changes, so the fix is on the plate. A failed
 * run for a token no longer asked for is history and stays in the Runs tab.
 */
export function TriggerFinding({ trigger }: { trigger: TriggerView | null | undefined }) {
  if (trigger === null || trigger === undefined || !triggerFailedInForce(trigger)) return null;
  return (
    <section className="drawer__region" aria-label="Why the manual trigger failed">
      <Finding
        title="Manual trigger failed"
        what={triggerFailure(trigger)}
        fix={TRIGGER_RETRY_FIX}
        lamp={healthLamp("failed")}
      />
    </section>
  );
}
