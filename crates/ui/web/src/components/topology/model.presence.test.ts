import { describe, expect, it } from "vitest";

import type { GraphNode, RepositoryGraph } from "../../api/types";
import { nth } from "../../test-utils";
import { FIXTURE_GRAPH, NAS, NIGHTLY } from "./fixture";
import { nodeLamp, topologyModel, topologyVerdict } from "./model";

/** A cluster repository the caller may not list: it exists for all the console knows. */
const HIDDEN: GraphNode = {
  ...NAS,
  id: "ClusterRepository/hidden",
  kind: "clusterRepository",
  name: "hidden",
  namespace: null,
  label: "hidden",
  health: "unknown",
  presence: "notVisible",
  missing: false,
};

function withHidden(): RepositoryGraph {
  return {
    ...FIXTURE_GRAPH,
    nodes: [...FIXTURE_GRAPH.nodes, HIDDEN],
    edges: [
      ...FIXTURE_GRAPH.edges,
      {
        ...nth(FIXTURE_GRAPH.edges, 0),
        id: "member/hidden",
        kind: "policyMembership",
        from: NIGHTLY.id,
        to: HIDDEN.id,
        health: "unknown",
      },
    ],
  };
}

describe("a node the caller may not see", () => {
  it("is drawn neutrally: not failed, not healthy, not a ghost", () => {
    const node = topologyModel(withHidden()).byId.get(HIDDEN.id);
    expect(node?.presence).toBe("notVisible");
    expect(node?.missing).toBe(false);
    expect(node?.lamp).toMatchObject({ key: "unknown", word: "Not visible to you" });
  });

  it("is not counted as a repository, and not as replicating nowhere", () => {
    const base = topologyVerdict(topologyModel(FIXTURE_GRAPH)).facts;
    const model = topologyModel(withHidden());
    const facts = topologyVerdict(model).facts;
    expect(facts.repositories).toBe(base.repositories);
    expect(facts.replicateNowhere).toBe(base.replicateNowhere);
    expect(facts.missing).toBe(base.missing);
    expect(model.byId.get(HIDDEN.id)?.replicatesNowhere).toBe(false);
  });

  it("does not make the board's verdict worse, or count as a state it cannot read", () => {
    const healthy: RepositoryGraph = {
      nodes: [{ ...NAS, health: "healthy" }, HIDDEN],
      edges: [],
      generatedAt: FIXTURE_GRAPH.generatedAt,
    };
    expect(topologyVerdict(topologyModel(healthy)).health).toBe("healthy");
  });

  it("reads presence, not the legacy missing flag", () => {
    // A server that sets only `presence` still draws the ghost.
    expect(nodeLamp({ ...NAS, presence: "missing", missing: false }).word).toBe(
      "referenced but not found",
    );
    expect(nodeLamp({ ...NAS, presence: "present", missing: true }).key).not.toBe("failed");
  });
});
