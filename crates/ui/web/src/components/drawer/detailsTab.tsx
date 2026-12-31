import { ScrollText } from "lucide-react";
import type { ReactNode } from "react";

import type { ConditionView } from "../../api/types";
import { ConditionsTable } from "../ConditionsTable";
import type { TabSpec } from "../Tabs";
import { DrawerSection } from "./DrawerSection";

/**
 * The "Details" tab every resource drawer ends with: whatever the kind adds
 * (`before` — relationships, lineage, sessions), then `status.conditions`
 * verbatim, and — when there are none — a sentence saying the operator has
 * not reconciled this `noun` yet (an empty list is not health).
 *
 * The tab is always there, whatever has arrived: a section that depends on a
 * late or refused read (the topology graph) appears inside it, so the tab
 * list never changes under the reader.
 *
 * Its own module rather than `views.tsx` (which value-imports every view, so a
 * view importing back from it would be a cycle) or `DrawerSection.tsx` (a
 * component module; a non-component export there breaks fast refresh).
 */
export function detailsTab(
  conditions: readonly ConditionView[],
  now: Date,
  noun: string,
  before?: ReactNode,
): TabSpec {
  return {
    id: "details",
    label: "Details",
    render: () => (
      <>
        {before}
        <DrawerSection title="Conditions" icon={ScrollText}>
          <ConditionsTable
            conditions={conditions}
            now={now}
            emptyNote={`No conditions yet: the operator has not reconciled this ${noun}.`}
          />
        </DrawerSection>
      </>
    ),
  };
}
