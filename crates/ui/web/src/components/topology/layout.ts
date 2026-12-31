/**
 * Running the ELK layout off the main thread.
 *
 * A topology of a few hundred nodes takes ELK tens to hundreds of
 * milliseconds; on the main thread that is a frozen console, and this one is
 * read at 3am. So the engine runs in a dedicated module worker
 * (`layout.worker.ts`) and this module is the small client that talks to it.
 *
 * It is also what keeps the engine out of the bundle every page load pays
 * for. What lands here is `elk-api` — about 10 kB of client — and a `new
 * Worker(new URL(…))`, the form Vite compiles into a separate emitted asset.
 * The 1.4 MB of generated layout code is only ever in that asset, and this
 * module is reached only from the lazy topology route.
 *
 * Everything about the *shape* of the graph — what goes to the engine and
 * what comes back — is `elk.ts`, pure and unit-tested. This module owns only
 * the transport: one engine per layout, its worker terminated either way, and
 * a failure rendered as a client `Problem` so the board fails the way every
 * other read on this console fails.
 */

import type { ELK, ElkNode } from "elkjs/lib/elk-api";
import ElkConstructor from "elkjs/lib/elk-api.js";
import { useEffect, useState } from "react";

import { CLIENT_PROBLEM_PREFIX, describeCause } from "../../api/problem";
import type { Problem } from "../../api/types";
import { type LaidOut, fromElkLayout, plateSize, toElkGraph } from "./elk";
import type { TopologyModel } from "./model";

/** The engine's surface this module uses; the rest of `ELK` is never called. */
export type LayoutEngine = Pick<ELK, "layout" | "terminateWorker">;

/** How an engine is made — swapped in tests, which have no `Worker`. */
export type LayoutEngineFactory = () => LayoutEngine;

/**
 * The real engine, driving `layout.worker.ts`.
 *
 * `workerFactory` rather than `workerUrl` because the URL elk would build for
 * itself is not the hashed asset path Vite emits; handing it the constructed
 * `Worker` is the only form that survives a production build. Constructing an
 * `ELK` starts the worker, so this is called per layout, not at import.
 */
export const createLayoutEngine: LayoutEngineFactory = () =>
  new ElkConstructor({
    workerFactory: () =>
      new Worker(new URL("./layout.worker.ts", import.meta.url), { type: "module" }),
  });

/** A layout in flight: its answer, and the handle that stops it. */
export interface RunningLayout {
  result: Promise<LaidOut>;
  /**
   * Terminate the worker. The promise is then never settled — the caller has
   * already stopped listening, and rejecting it would only raise an unhandled
   * rejection for an answer nobody wants.
   */
  cancel: () => void;
}

/**
 * Lay one model out on an engine of its own.
 *
 * One engine per run rather than a pool: a layout is rare (a route visit, a
 * 30s refetch), and a fresh worker cannot carry a previous run's state or
 * leave a stale answer to be matched up. It is terminated on success, on
 * failure and on `cancel`.
 */
export function layoutTopology(
  model: TopologyModel,
  factory: LayoutEngineFactory = createLayoutEngine,
): RunningLayout {
  const graph = toElkGraph(model);
  let started: LayoutEngine;
  try {
    started = factory();
  } catch (cause: unknown) {
    return {
      result: Promise.reject(
        new Error(`the layout worker could not start (${describeCause(cause)})`),
      ),
      cancel: () => undefined,
    };
  }
  const engine = started;
  const result = engine.layout(graph).then(
    (laid: ElkNode) => {
      engine.terminateWorker();
      return fromElkLayout(laid);
    },
    (cause: unknown) => {
      engine.terminateWorker();
      throw new Error(describeCause(cause));
    },
  );
  return {
    result,
    cancel: () => {
      engine.terminateWorker();
    },
  };
}

/**
 * A layout failure as a `Problem`, so the board's failure reads like every
 * other failure on this console: what, why, and the next step. The URN is the
 * client's own namespace — this problem never came from the API
 * (`api/problem.ts`).
 */
export function layoutProblem(message: string): Problem {
  const what = "The topology could not be laid out.";
  const why = `The layout worker did not return a usable graph (${message}).`;
  return {
    type: `${CLIENT_PROBLEM_PREFIX}layout`,
    title: "Layout failed",
    status: 0,
    detail: `${what} ${why}`,
    what,
    why,
    fix: "reload the page; if it persists, scope the view to one namespace so there is less to lay out",
    instance: "/topology",
  };
}

/**
 * What the layout depends on, as one string: the nodes (the two kinds the
 * engine pins to a column, and the size each plate draws at, which follows
 * its label) and the drawn edges, in order — exactly what `toElkGraph` hands
 * the engine. Two models with the same key lay out the
 * same, so a refresh that changed only a lamp, or only the read's timestamp,
 * needs no second layout.
 */
export function layoutKey(model: TopologyModel): string {
  const nodes = model.nodes.map((node) => {
    const { width, height } = plateSize(node.node.label);
    return `${node.id}\u0001${node.node.kind}\u0001${String(width)}x${String(height)}`;
  });
  const edges = model.edges
    .filter((edge) => !edge.dangling)
    .map((edge) => `${edge.id}\u0001${edge.from}\u0001${edge.to}`);
  return `${nodes.join("\u0002")}\u0003${edges.join("\u0002")}`;
}

/** What the board needs to know about the layout it is waiting for. */
export interface TopologyLayoutState {
  /**
   * The model to draw on `layout` — the one its positions belong to. Usually
   * the model passed in; while a *changed* graph is still being laid out it
   * is the previous one, so plates are never drawn at positions computed for
   * a different set of nodes.
   */
  model: TopologyModel | null;
  layout: LaidOut | null;
  problem: Problem | null;
  /** Nothing to draw yet: the first layout of this board is still running. */
  pending: boolean;
}

/** A graph to lay out, with the key it is known by. */
interface WantedLayout {
  /** The scope it was read for, then what it holds (`layoutKey`). */
  key: string;
  scope: string;
  model: TopologyModel;
}

/** A finished layout, tagged with the graph it was computed for. */
interface SettledLayout extends WantedLayout {
  layout: LaidOut | null;
  problem: Problem | null;
}

const NOTHING: TopologyLayoutState = { model: null, layout: null, problem: null, pending: false };
const PENDING: TopologyLayoutState = { model: null, layout: null, problem: null, pending: true };

/**
 * Lay `model` out, and keep the board on screen while the data under it is
 * refreshed.
 *
 * The graph is re-read every few seconds, and every read is a new model — a
 * new timestamp at the least. Laying out on every one would drop the board to
 * a skeleton each time, mid-read. So a layout is keyed by what it actually
 * depends on (`layoutKey`):
 *
 * - **Same nodes and edges**: no new layout. The new model — fresh lamps — is
 *   drawn on the positions already computed.
 * - **Changed nodes or edges**: a new layout starts, and until it lands the
 *   *previous* model stays up on its own layout, whole. The answer is stored
 *   tagged with its model for exactly this: new plates are never drawn at
 *   positions computed for nodes that are no longer there.
 * - **Nothing to lay out** (`null`): the board is forgotten.
 * - **Another scope**: the board is not carried over. `scope` names what the
 *   graph was read for (the namespace); a board is only ever kept up for its
 *   own. Without it, switching to a namespace whose graph was already cached
 *   — so there is no empty moment in between — showed the previous
 *   namespace's plates under the new one's heading until the layout landed.
 *
 * The worker is terminated when the graph moves on and on unmount.
 */
export function useTopologyLayout(
  model: TopologyModel | null,
  scope: string,
  factory: LayoutEngineFactory = createLayoutEngine,
): TopologyLayoutState {
  const key = model === null ? null : `${scope}\u0004${layoutKey(model)}`;
  const [wanted, setWanted] = useState<WantedLayout | null>(null);
  const [settled, setSettled] = useState<SettledLayout | null>(null);
  if ((wanted?.key ?? null) !== key) {
    // Adopted during render: the effect below then runs once per graph, not
    // once per read of the same graph.
    setWanted(model === null || key === null ? null : { key, scope, model });
    if (key === null) {
      setSettled(null);
    }
  }
  useEffect(() => {
    if (wanted === null) {
      return;
    }
    let listening = true;
    const running = layoutTopology(wanted.model, factory);
    running.result.then(
      (layout) => {
        if (listening) {
          setSettled({ ...wanted, layout, problem: null });
        }
      },
      (error: unknown) => {
        if (listening) {
          setSettled({ ...wanted, layout: null, problem: layoutProblem(describeCause(error)) });
        }
      },
    );
    return () => {
      listening = false;
      running.cancel();
    };
  }, [wanted, factory]);

  if (model === null || key === null) {
    return NOTHING;
  }
  if (settled === null) {
    return PENDING;
  }
  if (settled.key === key) {
    return { model, layout: settled.layout, problem: settled.problem, pending: false };
  }
  // A changed graph of the same scope, still being laid out: the last board
  // stays up meanwhile.
  return settled.layout !== null && settled.scope === scope
    ? { model: settled.model, layout: settled.layout, problem: null, pending: false }
    : PENDING;
}
