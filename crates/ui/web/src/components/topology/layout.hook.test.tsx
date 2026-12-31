import { act, renderHook } from "@testing-library/react";
import type { ElkNode } from "elkjs/lib/elk-api";
import { describe, expect, it } from "vitest";

import { NODE_HEIGHT, NODE_WIDTH, plateSize } from "./elk";
import { FIXTURE_GRAPH, NAS } from "./fixture";
import { type LayoutEngine, layoutKey, useTopologyLayout } from "./layout";
import { type TopologyModel, topologyModel } from "./model";

interface Run {
  graph: ElkNode;
  settle: (laid: ElkNode) => void;
  stopped: boolean;
}

/** Every engine the hook started, each answered by hand. */
class Engines {
  readonly started: Run[] = [];

  readonly factory = (): LayoutEngine => {
    const run: Run = { graph: { id: "" }, settle: () => undefined, stopped: false };
    this.started.push(run);
    return {
      layout: (graph: ElkNode): ReturnType<LayoutEngine["layout"]> => {
        run.graph = graph;
        return new Promise<ElkNode>((resolve) => {
          run.settle = resolve;
        });
      },
      terminateWorker: () => {
        run.stopped = true;
      },
    };
  };

  /** Answer the `i`th run with every node it was given, in a column. */
  async answer(i: number): Promise<void> {
    const run = this.started[i];
    if (run === undefined) throw new Error(`no layout run ${String(i)}`);
    await act(async () => {
      run.settle({
        id: "topology",
        width: 800,
        height: 400,
        children: (run.graph.children ?? []).map((child, row) => ({
          id: child.id,
          x: 24,
          y: row * 100,
          width: NODE_WIDTH,
          height: NODE_HEIGHT,
        })),
        edges: [],
      });
      await Promise.resolve();
    });
  }
}

const first = topologyModel(FIXTURE_GRAPH);
/** The same graph read again a poll later: a new object, a new timestamp, one lamp changed. */
const refreshed = topologyModel({
  ...FIXTURE_GRAPH,
  generatedAt: "2026-09-08T12:00:30Z",
  nodes: FIXTURE_GRAPH.nodes.map((node) =>
    node.id === NAS.id ? { ...node, health: "degraded" as const } : node,
  ),
});
/** A graph that really is different: one node fewer. */
const smaller = topologyModel({
  ...FIXTURE_GRAPH,
  nodes: FIXTURE_GRAPH.nodes.slice(1),
  generatedAt: "2026-09-08T12:01:00Z",
});

function mount(engines: Engines, model: TopologyModel | null, scope = "media") {
  return renderHook(({ m, s }) => useTopologyLayout(m, s, engines.factory), {
    initialProps: { m: model, s: scope },
  });
}

describe("layoutKey", () => {
  it("is the same for the same nodes and edges, whatever their health or the read's timestamp", () => {
    expect(layoutKey(refreshed)).toBe(layoutKey(first));
  });

  it("changes when a label changes the size of its plate", () => {
    const relabelled = (label: string) =>
      topologyModel({
        ...FIXTURE_GRAPH,
        nodes: FIXTURE_GRAPH.nodes.map((node) => (node.id === NAS.id ? { ...node, label } : node)),
      });
    const long = "a-namespace-with-a-long-name/a-repository-with-a-longer-name";
    expect(plateSize(long)).not.toEqual(plateSize(NAS.label));
    expect(layoutKey(relabelled(long))).not.toBe(layoutKey(first));
    // A label that draws at the same size needs no second layout.
    const same = `${NAS.label.slice(0, -1)}x`;
    expect(plateSize(same)).toEqual(plateSize(NAS.label));
    expect(layoutKey(relabelled(same))).toBe(layoutKey(first));
  });

  it("changes when a node or an edge comes or goes", () => {
    expect(layoutKey(smaller)).not.toBe(layoutKey(first));
    const fewerEdges = topologyModel({ ...FIXTURE_GRAPH, edges: FIXTURE_GRAPH.edges.slice(1) });
    expect(layoutKey(fewerEdges)).not.toBe(layoutKey(first));
  });
});

describe("useTopologyLayout", () => {
  it("is pending only until the first layout lands", async () => {
    const engines = new Engines();
    const { result } = mount(engines, first);
    expect(result.current).toMatchObject({ pending: true, layout: null, model: null });
    await engines.answer(0);
    expect(result.current.pending).toBe(false);
    expect(result.current.model).toBe(first);
    expect(result.current.layout?.nodes.size).toBe(first.nodes.length);
  });

  it("does not lay out again, or drop to pending, when a refresh changes only lamps and the timestamp", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first);
    await engines.answer(0);
    const layout = result.current.layout;
    rerender({ m: refreshed, s: "media" });
    expect(engines.started).toHaveLength(1);
    expect(result.current.pending).toBe(false);
    // The same positions, drawn with the new read's lamps.
    expect(result.current.layout).toBe(layout);
    expect(result.current.model).toBe(refreshed);
  });

  it("keeps the previous board, whole, until a changed graph's layout is ready", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first);
    await engines.answer(0);
    const layout = result.current.layout;
    rerender({ m: smaller, s: "media" });
    expect(engines.started).toHaveLength(2);
    // Still the old model on the old layout: never new plates at old positions.
    expect(result.current).toMatchObject({ pending: false, model: first, layout });
    await engines.answer(1);
    expect(result.current.model).toBe(smaller);
    expect(result.current.layout?.nodes.size).toBe(smaller.nodes.length);
    expect(result.current.layout?.nodes.has(NAS.id)).toBe(smaller.byId.has(NAS.id));
  });

  it("stops a layout the graph has moved on from, and ignores its answer", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first);
    rerender({ m: smaller, s: "media" });
    expect(engines.started[0]?.stopped).toBe(true);
    await engines.answer(0);
    expect(result.current.pending).toBe(true);
    await engines.answer(1);
    expect(result.current.model).toBe(smaller);
  });

  it("forgets the board when there is nothing to lay out, so another scope never flashes this one", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first);
    await engines.answer(0);
    rerender({ m: null, s: "media" });
    expect(result.current).toMatchObject({ pending: false, layout: null, model: null });
    rerender({ m: smaller, s: "media" });
    expect(result.current).toMatchObject({ pending: true, layout: null, model: null });
  });

  it("stops the worker on unmount", () => {
    const engines = new Engines();
    const { unmount } = mount(engines, first);
    unmount();
    expect(engines.started[0]?.stopped).toBe(true);
  });

  it("never shows one scope's board under another, even when the other's graph was already cached", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first, "media");
    await engines.answer(0);
    // Straight from one model to the next: the new scope's graph was cached,
    // so there is no moment with nothing to lay out in between.
    rerender({ m: smaller, s: "billing" });
    expect(result.current).toMatchObject({ pending: true, layout: null, model: null });
    await engines.answer(1);
    expect(result.current.model).toBe(smaller);
  });

  it("lays the same graph out again for another scope rather than reusing the first one's", async () => {
    const engines = new Engines();
    const { result, rerender } = mount(engines, first, "media");
    await engines.answer(0);
    rerender({ m: first, s: "billing" });
    expect(result.current.pending).toBe(true);
    expect(engines.started).toHaveLength(2);
  });
});
