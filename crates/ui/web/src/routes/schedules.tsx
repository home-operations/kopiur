import { createFileRoute } from "@tanstack/react-router";
import { CalendarClock } from "lucide-react";
import { useState } from "react";

import { useSchedules } from "../api/hooks";
import type { ScheduleRow } from "../api/types";
import { EmptyState } from "../components/EmptyState";
import { ListToolbar, NoMatches } from "../components/ListToolbar";
import { filterByName } from "../components/nameFilter";
import { QueryState } from "../components/QueryState";
import { visibleData } from "../components/readState";
import { ScheduleTable } from "../components/ScheduleTable";
import { useClearFilters, useNameQuery } from "../components/useNameQuery";
import { SuspendToggle } from "../components/actions/SuspendToggle";
import { useCurrentNamespace } from "../util/namespace";
import { useNow } from "../util/useNow";

/**
 * Schedules — every `SnapshotSchedule`, with the one control an operator
 * reaches for at 3am: stop this thing firing.
 *
 * The suspend control is per row and judged per row. `/me`'s capability flags
 * are answers *for a namespace* (addenda item 17), so a schedule in `media`
 * and one in `prod` are two different questions, and a user holding a single
 * namespaced RoleBinding sees their own row enabled and the other refused
 * with the reason — rather than everything disabled, which is what a
 * page-scoped review would produce.
 *
 * The cron is shown exactly as written, `H` jitter token included. A schedule
 * is suspended at `spec.schedule.suspend`, not `spec.suspend`; the suspend
 * confirmation names the field (`actions/suspendable.ts`).
 *
 * One confirmation is open at a time, across the whole ledger. Two open
 * questions in a table of near-identical rows is how the wrong schedule gets
 * suspended. It opens in a popover pinned to the row's button (the table's
 * card clips, so it is pinned on screen rather than hung inside it), and the
 * answer is a toast.
 */
export const Route = createFileRoute("/schedules")({
  component: Schedules,
});

/** `namespace/name` of the row whose confirmation is open. */
type OpenRow = string | null;

function Schedules() {
  const namespace = useCurrentNamespace();
  // The table's ages tick (`useNow`); it does not read the clock itself.
  const now = useNow();
  const schedules = useSchedules(namespace);
  const [open, setOpen] = useState<OpenRow>(null);
  const [query, setQuery] = useNameQuery();
  const clear = useClearFilters(["q"]);
  const [toolsSlot, setToolsSlot] = useState<HTMLElement | null>(null);
  const scope = namespace ?? "all namespaces";
  // Nothing once the read is refused (`readState.ts`).
  const all = visibleData(schedules) ?? [];
  const rows = filterByName(all, query);

  return (
    <div className="page">
      <ListToolbar
        what="schedules"
        query={query}
        onQuery={setQuery}
        shown={rows.length}
        total={all.length}
        toolsRef={setToolsSlot}
      />

      <section className="page__section" aria-label="Schedules">
        <QueryState
          query={schedules}
          what="schedules"
          rows={6}
          isEmpty={(data) => data.length === 0}
          empty={
            <EmptyState title={`No schedules in ${scope}`} icon={CalendarClock}>
              A <span className="mono">SnapshotSchedule</span> runs a{" "}
              <span className="mono">SnapshotPolicy</span> on a cron, in a timezone. Without one, a
              policy only runs when a snapshot is started from it by hand.
            </EmptyState>
          }
        >
          {() =>
            rows.length === 0 ? (
              <NoMatches what="schedules" total={all.length} onClear={clear} />
            ) : (
              <ScheduleTable
                now={now}
                schedules={rows}
                toolsSlot={toolsSlot}
                renderAction={(schedule) => (
                  <SuspendToggle
                    kind="schedule"
                    name={schedule.name}
                    namespace={schedule.namespace}
                    suspended={schedule.suspended}
                    consequence="this cron is not evaluated at all, so the policy it fires goes unrun"
                    inLedger
                    align="end"
                    strategy="fixed"
                    open={open === rowId(schedule)}
                    onOpenChange={(next) => {
                      setOpen((current) =>
                        next ? rowId(schedule) : current === rowId(schedule) ? null : current,
                      );
                    }}
                  />
                )}
              />
            )
          }
        </QueryState>
      </section>
    </div>
  );
}

/** The row's stable key, and the value `open` holds while its panel is up. */
function rowId(schedule: ScheduleRow): string {
  return `${schedule.namespace}/${schedule.name}`;
}
