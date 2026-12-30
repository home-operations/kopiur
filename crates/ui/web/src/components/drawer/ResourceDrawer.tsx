import { SearchX } from "lucide-react";
import { Fragment, useMemo, useState } from "react";

import {
  useGraph,
  useMaintenance,
  usePolicies,
  usePolicy,
  useReplications,
  useRepositories,
  useRepository,
  useRestore,
  useSchedules,
  useSnapshot,
} from "../../api/hooks";
import type { Problem } from "../../api/types";
import { EmptyState } from "../EmptyState";
import { ErrorState } from "../ErrorState";
import { LampBadge } from "../HealthBadge";
import { type InspectTarget, inspectToken, useInspect } from "../inspect";
import { KIND_META } from "../kind";
import { LoadingState } from "../LoadingState";
import { type ReadLike, type StaleRead, readState, visibleData } from "../readState";
import { SidePanel } from "../SidePanel";
import { StaleNotice } from "../StaleNotice";
import { Tabs } from "../Tabs";
import { topologyModel, type TopologyModel } from "../topology/model";
import { useExiting } from "../useExiting";
import { useCurrentNamespace } from "../../util/namespace";
import { useNow } from "../../util/useNow";
import type { DrawerData } from "./drawerData";
import { EdgeList, GhostFinding } from "./GraphSections";
import { graphContext } from "./graphFacts";
import { drawerView } from "./views";

/**
 * The resource drawers: whatever `?inspect=` names, bottom first, over
 * whatever page is open.
 *
 * Mounted once, by the shell. A resource opened from a drawer opens its own
 * drawer on top; closing the top one — clicking out, Escape, Back — uncovers
 * the one beneath. Each level is mounted for good once used and shows
 * whatever the stack holds at its place: a level the stack no longer reaches
 * slides away and then renders nothing, and a level whose resource changes
 * swaps the body, not the panel, so focus still goes home to whatever opened
 * it.
 */
export function ResourceDrawer() {
  const { stack, close } = useInspect();
  const [levels, setLevels] = useState(stack.length);
  if (stack.length > levels) {
    // Adopted during render, so a new drawer never misses its first frame.
    setLevels(stack.length);
  }
  return (
    <>
      {Array.from({ length: Math.max(levels, stack.length) }, (_, index) => (
        <DrawerLevel
          // A level is a place in the stack, whatever it shows.
          key={index}
          index={index}
          target={stack[index] ?? null}
          panelsAbove={Math.max(0, stack.length - 1 - index)}
          onClose={close}
        />
      ))}
    </>
  );
}

interface DrawerLevelProps {
  index: number;
  target: InspectTarget | null;
  panelsAbove: number;
  onClose: () => void;
}

/** One place in the stack: its drawer, lingering while it slides away. */
function DrawerLevel({ index, target, panelsAbove, onClose }: DrawerLevelProps) {
  // Once the stack stops reaching this level, its last resource stays on
  // screen while the panel slides away.
  const { shown, leaving, exited } = useExiting(target, sameTarget);
  if (shown === null) return null;
  return (
    <Drawer
      target={shown}
      onClose={onClose}
      leaving={leaving}
      onExited={exited}
      depth={index}
      panelsAbove={panelsAbove}
    />
  );
}

function sameTarget(a: InspectTarget, b: InspectTarget): boolean {
  return inspectToken(a) === inspectToken(b);
}

type Loaded =
  | { state: "loading" }
  | { state: "missing"; graph?: TopologyModel | undefined }
  | { state: "error"; problem: Problem }
  | { state: "ready"; data: DrawerData; stale: StaleRead | null; retry: () => void };

interface Query<T> extends ReadLike<T> {
  refetch: () => unknown;
}

/**
 * A read's state as the drawer's; a 404 is "gone", like a name missing from a
 * list. A refresh that fails over an answer the drawer already shows keeps the
 * drawer — and whatever is half-typed into its forms — and is reported as
 * `stale` (`readState.ts`).
 */
function settle<T>(query: Query<T>, pick: (data: T) => DrawerData | undefined): Loaded {
  const read = readState(query);
  if (read.state === "failed") {
    return read.problem.status === 404
      ? { state: "missing" }
      : { state: "error", problem: read.problem };
  }
  if (read.state === "loading") return { state: "loading" };
  const data = pick(read.data);
  return data === undefined
    ? { state: "missing" }
    : { state: "ready", data, stale: read.stale, retry: () => void query.refetch() };
}

function named<T extends { name: string }>(rows: readonly T[], name: string): T | undefined {
  return rows.find((row) => row.name === name);
}

/**
 * What the drawer shows, read the cheapest honest way: a kind with a detail
 * read asks for that one object, all of it; a kind without one reads its
 * namespace's list — already cached when the drawer was opened from that
 * list — and picks the row out by name.
 *
 * Every hook is called on every render (hooks cannot be conditional); only
 * the one for this kind is enabled.
 */
function useDrawerData(target: InspectTarget): Loaded {
  // What the topology board knows about it — relationships both ways, what it
  // admits, the ghosts it names — for the three kinds on the board, in the
  // console's scope. A refused or pending graph only means the drawer says
  // less; it never holds the drawer up.
  const scope = useCurrentNamespace();
  const onBoard =
    target.kind === "repository" ||
    target.kind === "clusterRepository" ||
    target.kind === "snapshotPolicy";
  const graphRead = useGraph(scope, { enabled: onBoard });
  // Nothing once a read is refused (`visibleData`), here and for the rows below.
  const graphData = visibleData(graphRead);
  const graph = useMemo(
    () => (graphData !== undefined ? topologyModel(graphData) : undefined),
    [graphData],
  );
  const loaded = useDrawerRead(target, graph);
  return loaded.state === "missing" ? { state: "missing", graph } : loaded;
}

function useDrawerRead(target: InspectTarget, graph: TopologyModel | undefined): Loaded {
  const { kind, name } = target;
  const ns = target.namespace ?? "";
  const isRepo = kind === "repository" || kind === "clusterRepository";
  const isReplication = kind === "repositoryReplication" || kind === "snapshotReplication";
  const repository = useRepository(
    KIND_META[kind === "clusterRepository" ? "clusterRepository" : "repository"].slug,
    name,
    kind === "clusterRepository" ? undefined : ns,
    { enabled: isRepo },
  );
  // The rows that give a repository's chain its live pills: cluster-wide,
  // because what writes into or copies a repository can live anywhere.
  const policyRows = usePolicies(undefined, { enabled: isRepo });
  const replicationRows = useReplications(undefined, { enabled: isRepo });
  const repositoryRows = useRepositories(undefined, { enabled: kind === "snapshotPolicy" });
  const policy = usePolicy(ns, name, { enabled: kind === "snapshotPolicy" });
  const snapshot = useSnapshot(ns, name, { enabled: kind === "snapshot" });
  const restore = useRestore(ns, name, { enabled: kind === "restore" });
  const schedules = useSchedules(ns, { enabled: kind === "snapshotSchedule" });
  const maintenance = useMaintenance(ns, { enabled: kind === "maintenance" });
  const replications = useReplications(ns, { enabled: isReplication });

  switch (kind) {
    case "repository":
    case "clusterRepository":
      return settle(repository, (detail) => ({
        kind,
        detail,
        policies: visibleData(policyRows),
        replications: visibleData(replicationRows),
        graph,
      }));
    case "snapshotPolicy":
      return settle(policy, (detail) => ({
        kind,
        detail,
        repositories: visibleData(repositoryRows),
        graph,
      }));
    case "snapshot":
      return settle(snapshot, (detail) => ({ kind, detail }));
    case "restore":
      return settle(restore, (detail) => ({ kind, detail }));
    case "snapshotSchedule":
      return settle(schedules, (rows) => {
        const row = named(rows, name);
        return row && { kind, row };
      });
    case "maintenance":
      return settle(maintenance, (rows) => {
        const row = named(rows, name);
        return row && { kind, row };
      });
    case "repositoryReplication":
      return settle(replications, (view) => {
        const row = named(view.repository, name);
        return row && { kind, row };
      });
    case "snapshotReplication":
      return settle(replications, (view) => {
        const row = named(view.snapshot, name);
        return row && { kind, row };
      });
  }
}

interface DrawerProps {
  target: InspectTarget;
  onClose: () => void;
  leaving: boolean;
  onExited: () => void;
  depth: number;
  panelsAbove: number;
}

function Drawer({ target, onClose, leaving, onExited, depth, panelsAbove }: DrawerProps) {
  const loaded = useDrawerData(target);
  const meta = KIND_META[target.kind];
  const token = inspectToken(target);
  // The open tab belongs to the resource on screen: walking to another one
  // starts it afresh. Until the reader picks one it is the view's own opening
  // tab (a failed run's log), settled the first time the resource shows — so
  // a state that changes later never moves the reader off the tab they are on.
  const [tab, setTab] = useState<{ token: string; id: string | null }>({ token, id: null });
  const chosen = tab.token === token ? tab.id : null;
  // The drawer's ages and countdowns tick; nothing inside it reads the clock
  // for itself.
  const now = useNow();
  const view = loaded.state === "ready" ? drawerView(loaded.data, now) : undefined;
  if (view !== undefined && chosen === null) {
    // Adopted during render, so the drawer never paints its first tab first.
    setTab({ token, id: view.initialTab ?? view.tabs[0]?.id ?? "" });
  }
  const selected = chosen ?? view?.initialTab ?? "";
  return (
    <SidePanel
      kind={target.kind}
      label={
        <>
          {target.namespace !== undefined ? (
            <span className="side-panel__ns">{target.namespace}/</span>
          ) : null}
          {target.name}
        </>
      }
      status={view !== undefined ? <LampBadge lamp={view.lamp} /> : undefined}
      onClose={onClose}
      leaving={leaving}
      onExited={onExited}
      depth={depth}
      panelsAbove={panelsAbove}
      layout="fill"
      footer={
        // Keyed by the resource: a level that walks to another resource keeps
        // its panel but must not keep its questions. Unkeyed, a delete or a
        // restore opened on A stayed open — answers and all — over B.
        view?.actions !== undefined && view.actions !== null ? (
          <Fragment key={token}>{view.actions}</Fragment>
        ) : undefined
      }
    >
      {view !== undefined ? (
        <>
          {loaded.state === "ready" && loaded.stale !== null ? (
            <div className="drawer__head">
              <StaleNotice stale={loaded.stale} onRetry={loaded.retry} />
            </div>
          ) : null}
          {view.head}
          {view.tabs.length > 1 ? (
            <Tabs
              // A new resource is a new panel: nothing opened inside the last
              // one's tab (a history, a section) stays open over this one.
              key={token}
              label={view.tabsLabel}
              tabs={view.tabs}
              selected={selected}
              onSelect={(id) => {
                setTab({ token, id });
              }}
            />
          ) : (
            <div className="drawer__panel">{view.tabs[0]?.render()}</div>
          )}
        </>
      ) : (
        <div className="drawer__panel">
          {loaded.state === "loading" ? (
            <LoadingState what={`${meta.label} ${target.name}`} rows={4} />
          ) : loaded.state === "error" ? (
            <ErrorState problem={loaded.problem} what={`${meta.label} ${target.name}`} />
          ) : (
            <Missing
              target={target}
              graph={loaded.state === "missing" ? loaded.graph : undefined}
            />
          )}
        </div>
      )}
    </SidePanel>
  );
}

/**
 * A resource the cluster does not have. When the topology graph knows it as a
 * ghost — something refers to it, but it is not there — say so as a finding,
 * with what refers to it; otherwise it may simply have been deleted.
 */
function Missing({ target, graph }: { target: InspectTarget; graph: TopologyModel | undefined }) {
  const meta = KIND_META[target.kind];
  const context = graphContext(graph, target);
  if (context?.node.missing === true) {
    return (
      <>
        <GhostFinding
          name={target.name}
          fix="create it, or point the objects below at one that exists"
        />
        <EdgeList
          heading="Pointed at by"
          empty="Nothing on the board points here."
          edges={context.inbound}
          other={(edge) => edge.from}
          model={context.model}
          namespace={target.namespace}
        />
      </>
    );
  }
  const where = target.namespace !== undefined ? ` in ${target.namespace}` : "";
  return (
    <EmptyState title="Not found" icon={SearchX}>
      No {meta.label} named {target.name}
      {where}. It may have been deleted.
    </EmptyState>
  );
}
