import { ScrollText } from "lucide-react";

import type { ConditionView } from "../../api/types";
import { ConditionsTable } from "../ConditionsTable";
import type { TabSpec } from "../Tabs";
import { DrawerSection } from "./DrawerSection";

/**
 * The "Conditions" tab every resource drawer ends with: `status.conditions`
 * verbatim, and — when there are none — a sentence saying the operator has not
 * reconciled this `noun` yet (an empty list is not health).
 *
 * Its own module rather than `views.tsx` (which value-imports every view, so a
 * view importing back from it would be a cycle) or `DrawerSection.tsx` (a
 * component module; a non-component export there breaks fast refresh).
 */
export function conditionsTab(
  conditions: readonly ConditionView[],
  now: Date,
  noun: string,
): TabSpec {
  return {
    id: "conditions",
    label: "Conditions",
    render: () => (
      <DrawerSection title="Conditions" icon={ScrollText}>
        <ConditionsTable
          conditions={conditions}
          now={now}
          emptyNote={`No conditions yet: the operator has not reconciled this ${noun}.`}
        />
      </DrawerSection>
    ),
  };
}
