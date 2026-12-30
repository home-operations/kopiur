import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { renderWithRouter } from "../../test-utils";
import { NAS } from "./fixture";
import { topologyModel } from "./model";
import { NodeCard } from "./NodeCard";

function card(presence: "present" | "notVisible") {
  const model = topologyModel({
    nodes: [
      { ...NAS, presence, missing: false, health: presence === "present" ? "healthy" : "unknown" },
    ],
    edges: [],
    generatedAt: "2026-09-08T12:00:00Z",
  });
  const node = model.byId.get(NAS.id);
  if (node === undefined) throw new Error("no node");
  return <NodeCard node={node} />;
}

describe("NodeCard", () => {
  it("opens a repository the console can see", async () => {
    renderWithRouter(card("present"));
    expect(await screen.findByRole("link", { name: /nas/ })).toHaveAttribute(
      "data-presence",
      "present",
    );
  });

  it("is not draggable: a drag on a plate pans the board, it does not carry the link off", async () => {
    renderWithRouter(card("present"));
    expect(await screen.findByRole("link")).toHaveAttribute("draggable", "false");
  });

  it("draws one the caller may not see neutrally, with nothing to open", async () => {
    renderWithRouter(card("notVisible"));
    const plate = await screen.findByRole("group", { name: /nas/ });
    expect(plate).toHaveAttribute("data-presence", "notVisible");
    expect(plate).toHaveAttribute("data-health", "unknown");
    expect(plate).not.toHaveAttribute("data-missing");
    expect(plate).toHaveTextContent("Not visible to you");
    expect(screen.queryByRole("link")).toBeNull();
  });
});
