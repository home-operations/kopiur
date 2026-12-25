import { useState } from "react";

import { SEARCH_MIN_CHARS, usePolicies, useRepositories, useSnapshots } from "../api/hooks";
import type { SnapshotRow } from "../api/types";
import { relativeTime } from "../util/format";
import { useCurrentNamespace } from "../util/namespace";
import { KindChip } from "./KindMark";
import { useNamespaceOptions } from "./namespaceOptions";
import { repositoryKey } from "./pickerChoices";
import { PickerField } from "./PickerField";
import type { PickerOption } from "./PickerOptions";
import { pickerStatus } from "./pickerStatus";
import { visibleData } from "./readState";

/** Fetch only after the field's list is first opened. */
function useOpened(): [boolean, () => void] {
  const [opened, setOpened] = useState(false);
  return [
    opened,
    () => {
      setOpened(true);
    },
  ];
}

interface FieldProps {
  id: string;
  label: string;
  /** What choosing nothing means; the list then has a Clear button. */
  emptyLabel: string;
  hint?: string | undefined;
  strategy?: "absolute" | "fixed" | undefined;
}

/**
 * A form's namespace, picked from the switcher's list. A namespace the caller
 * cannot list can still be typed into the filter and taken as it is.
 */
export function NamespaceField({
  value,
  onChange,
  ...field
}: FieldProps & { value: string; onChange: (value: string) => void }) {
  const [opened, onOpen] = useOpened();
  const { options, status } = useNamespaceOptions(opened);
  return (
    <PickerField
      {...field}
      value={value}
      onChange={onChange}
      options={options}
      status={status}
      search="namespaces"
      freeform
      onOpen={onOpen}
    />
  );
}

/**
 * `SnapshotPolicy` names, any number, picked from the policies in the shell's
 * scope. One name may exist in several namespaces; it is listed once, with
 * where.
 */
export function PolicyField({
  value,
  onChange,
  ...field
}: FieldProps & { value: readonly string[]; onChange: (value: string[]) => void }) {
  const [opened, onOpen] = useOpened();
  const policies = usePolicies(useCurrentNamespace(), { enabled: opened });
  const where = new Map<string, string[]>();
  for (const policy of visibleData(policies) ?? []) {
    where.set(policy.name, [...(where.get(policy.name) ?? []), policy.namespace]);
  }
  const options: PickerOption[] = [...where].map(([name, namespaces]) => ({
    value: name,
    label: name,
    icon: <KindChip kind="snapshotPolicy" size="sm" />,
    meta: namespaces.join(", "),
  }));
  return (
    <PickerField
      {...field}
      multiple
      value={value}
      onChange={onChange}
      options={options}
      status={pickerStatus(policies)}
      search="policies"
      freeform
      onOpen={onOpen}
    />
  );
}

/**
 * Repositories, any number, picked from the ones in the shell's scope —
 * namespaced and cluster-scoped together, each with its kind chip. A choice
 * is the repository's qualified key, which carries its kind and namespace, so
 * two repositories with one name are never confused; a typed name is sent
 * bare and located in the listing's namespace.
 */
export function RepositoryField({
  value,
  onChange,
  ...field
}: FieldProps & { value: readonly string[]; onChange: (value: string[]) => void }) {
  const [opened, onOpen] = useOpened();
  const repositories = useRepositories(useCurrentNamespace(), { enabled: opened });
  const options: PickerOption[] = (visibleData(repositories) ?? []).map((repo) => {
    const cluster = repo.kindPath === "cluster-repository";
    return {
      value: repositoryKey(repo.kindPath, repo.namespace, repo.name),
      label: repo.name,
      icon: <KindChip kind={cluster ? "clusterRepository" : "repository"} size="sm" />,
      meta: cluster ? "cluster" : (repo.namespace ?? undefined),
    };
  });
  return (
    <PickerField
      {...field}
      multiple
      value={value}
      onChange={onChange}
      options={options}
      status={pickerStatus(repositories)}
      search="repositories"
      freeform
      // Before the list is fetched, a key still reads as the name.
      labelFor={(key) => key.split("/").at(-1) ?? key}
      onOpen={onOpen}
    />
  );
}

/** The phases whose snapshots hold files: the ones the server lets a session browse. */
const BROWSABLE_PHASES = "succeeded,discovered";

/**
 * One snapshot to browse, picked from the newest in the shell's scope that
 * wrote something. A choice is `namespace/name`, so two snapshots with one
 * name in different namespaces are never confused.
 *
 * Only the newest page is loaded on opening; a typed name is also asked of
 * the server (`q=`), so a backup older than that page can still be found.
 */
export function SnapshotField({
  id,
  label,
  value,
  onChange,
  placeholder,
  strategy,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  strategy?: "absolute" | "fixed" | undefined;
}) {
  const [opened, onOpen] = useOpened();
  const [typed, setTyped] = useState("");
  const scope = useCurrentNamespace();
  const newest = useSnapshots(
    { namespace: scope, phase: BROWSABLE_PHASES, limit: 200 },
    { enabled: opened },
  );
  const term = typed.trim();
  const named = useSnapshots(
    { namespace: scope, phase: BROWSABLE_PHASES, q: term, limit: 50 },
    { enabled: opened && term.length >= SEARCH_MIN_CHARS },
  );
  const rows = new Map<string, SnapshotRow>();
  for (const row of [...(visibleData(newest)?.items ?? []), ...(visibleData(named)?.items ?? [])]) {
    rows.set(`${row.namespace}/${row.name}`, row);
  }
  const options: PickerOption[] = [...rows].map(([key, row]) => ({
    value: key,
    label: row.name,
    icon: <KindChip kind="snapshot" size="sm" />,
    meta: [
      scope === undefined ? row.namespace : null,
      row.policy ?? null,
      row.endTime != null ? relativeTime(row.endTime) : null,
    ]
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
      // Before the list is fetched, the chosen key still reads as the name.
      labelFor={(key) => key.split("/").at(-1) ?? key}
      onOpen={onOpen}
      strategy={strategy}
    />
  );
}
