import { useState } from "react";

import { SEARCH_MIN_CHARS, usePolicies, useRepositories, useSnapshots } from "../../api/hooks";
import type { SnapshotRow } from "../../api/types";
import { relativeTime } from "../../util/format";
import { useCurrentNamespace } from "../../util/namespace";
import { KindGlyph } from "../KindMark";
import { repositoryKey } from "../pickerChoices";
import { PickerField } from "../PickerField";
import type { PickerOption } from "../PickerOptions";
import { useNamespaceOptions } from "../namespaceOptions";
import { pickerStatus } from "../pickerStatus";
import { visibleData } from "../readState";
import { resolveName, resolveRef } from "./restorePick";

/**
 * The restore form's three pickers: one snapshot, one policy, one repository.
 *
 * Each lists what the caller may see in the console's scope, fetched when its
 * list is first opened, and each takes typed text as well (`freeform`): a
 * list that is refused, still loading, or simply does not hold the object
 * must not stop someone who knows its name. A choice is `namespace/name` (a
 * repository's is its qualified key) and is shown as that, so two objects
 * with one name in different namespaces are never confused; typed text
 * without a namespace means the restore's own.
 *
 * Typed text and Enter take only what was typed, exactly (`restorePick.ts`):
 * never the only partial match, and never one of several objects that share
 * a name.
 */
interface RefFieldProps {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  /** What the button says while nothing is chosen. */
  placeholder: string;
}

/** The phases whose snapshots hold files to restore. */
const RESTORABLE_PHASES = "succeeded,discovered";

/**
 * One snapshot to restore, from the newest in scope that wrote something. A
 * typed name is also asked of the server (`q=`), so a backup older than the
 * first page can still be found.
 */
export function SnapshotRefField({ id, label, value, onChange, placeholder }: RefFieldProps) {
  const [opened, setOpened] = useState(false);
  const [typed, setTyped] = useState("");
  const scope = useCurrentNamespace();
  const newest = useSnapshots(
    { namespace: scope, phase: RESTORABLE_PHASES, limit: 200 },
    { enabled: opened },
  );
  const term = typed.trim();
  const named = useSnapshots(
    { namespace: scope, phase: RESTORABLE_PHASES, q: term, limit: 50 },
    { enabled: opened && term.length >= SEARCH_MIN_CHARS },
  );
  const rows = new Map<string, SnapshotRow>();
  for (const row of [...(visibleData(newest)?.items ?? []), ...(visibleData(named)?.items ?? [])]) {
    rows.set(`${row.namespace}/${row.name}`, row);
  }
  const options: PickerOption[] = [...rows].map(([key, row]) => ({
    value: key,
    label: key,
    icon: <KindGlyph kind="snapshot" />,
    meta: [row.policy ?? null, row.endTime != null ? relativeTime(row.endTime) : null]
      .filter((part) => part !== null && part.length > 0)
      .join(" · "),
  }));
  return (
    <PickerField
      id={id}
      label={label}
      value={value}
      onChange={onChange}
      options={options}
      status={pickerStatus(newest, named)}
      placeholder={placeholder}
      search="snapshots"
      onSearch={setTyped}
      freeform
      resolveTyped={resolveRef}
      onOpen={() => {
        setOpened(true);
      }}
      strategy="fixed"
    />
  );
}

/** One `SnapshotPolicy`, whose latest snapshot is restored. */
export function PolicyRefField({ id, label, value, onChange, placeholder }: RefFieldProps) {
  const [opened, setOpened] = useState(false);
  const scope = useCurrentNamespace();
  const policies = usePolicies(scope, { enabled: opened });
  const options: PickerOption[] = (visibleData(policies) ?? []).map((policy) => ({
    value: `${policy.namespace}/${policy.name}`,
    label: `${policy.namespace}/${policy.name}`,
    icon: <KindGlyph kind="snapshotPolicy" />,
  }));
  return (
    <PickerField
      id={id}
      label={label}
      value={value}
      onChange={onChange}
      options={options}
      status={pickerStatus(policies)}
      placeholder={placeholder}
      search="policies"
      freeform
      resolveTyped={resolveRef}
      onOpen={() => {
        setOpened(true);
      }}
      strategy="fixed"
    />
  );
}

/**
 * The repository to read from, when the source cannot say (a kopia identity)
 * or the inferred one is not wanted. Choosing nothing lets the server infer it.
 */
export function RepositoryRefField({
  id,
  label,
  value,
  onChange,
  emptyLabel,
}: Omit<RefFieldProps, "placeholder"> & { emptyLabel: string }) {
  const [opened, setOpened] = useState(false);
  const repositories = useRepositories(useCurrentNamespace(), { enabled: opened });
  const options: PickerOption[] = (visibleData(repositories) ?? []).map((repo) => {
    const cluster = repo.kindPath === "cluster-repository";
    const key = repositoryKey(repo.kindPath, repo.namespace, repo.name);
    return {
      value: key,
      label: key,
      icon: <KindGlyph kind={cluster ? "clusterRepository" : "repository"} />,
    };
  });
  return (
    <PickerField
      id={id}
      label={label}
      value={value}
      onChange={onChange}
      options={options}
      status={pickerStatus(repositories)}
      emptyLabel={emptyLabel}
      search="repositories"
      freeform
      resolveTyped={resolveRef}
      onOpen={() => {
        setOpened(true);
      }}
      strategy="fixed"
    />
  );
}

/**
 * The namespace a restore is created in — and so the namespace of the claim
 * it writes. The console's namespace list, taken exactly: typing `prod` and
 * Enter is `prod`, never the `prod-eu` that happens to be the only match.
 */
export function DestinationNamespaceField({
  id,
  label,
  value,
  onChange,
  emptyLabel,
  hint,
}: Omit<RefFieldProps, "placeholder"> & { emptyLabel: string; hint: string }) {
  const [opened, setOpened] = useState(false);
  const { options, status } = useNamespaceOptions(opened);
  return (
    <PickerField
      id={id}
      label={label}
      value={value}
      onChange={onChange}
      options={options}
      status={status}
      emptyLabel={emptyLabel}
      hint={hint}
      search="namespaces"
      freeform
      resolveTyped={resolveName}
      onOpen={() => {
        setOpened(true);
      }}
      strategy="fixed"
    />
  );
}
