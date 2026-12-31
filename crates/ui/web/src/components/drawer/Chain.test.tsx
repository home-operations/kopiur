import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { nth, renderWithRouter } from "../../test-utils";
import { healthLamp } from "../health";
import { Chain } from "./Chain";

describe("Chain", () => {
  it("names what feeds this resource, then what it feeds, in order — and not the resource itself", async () => {
    renderWithRouter(
      <Chain
        namespace="media"
        before={[
          {
            label: "Fired by",
            items: [
              { ref: { kind: "snapshotSchedule", namespace: "media", name: "nightly-cron" } },
            ],
          },
        ]}
        after={[
          {
            label: "Writes into",
            items: [
              {
                ref: { kind: "repository", namespace: "media", name: "nas" },
                health: healthLamp("failed"),
              },
              { text: "Vault/elsewhere" },
            ],
          },
        ]}
      />,
    );
    const chain = await screen.findByRole("list", { name: "Where this sits" });
    const steps = within(chain).getAllByRole("listitem", { name: /./ });
    expect(steps.map((s) => s.getAttribute("aria-label"))).toEqual(["Fired by", "Writes into"]);
    expect(within(nth(steps, 0)).getByRole("link", { name: /nightly-cron/ })).toBeInTheDocument();
    // The panel is already about this resource: it is not a step of its own.
    expect(chain).not.toHaveTextContent(/this policy/i);
    const into = nth(steps, 1);
    expect(within(into).getByRole("link", { name: /nas/ })).toBeInTheDocument();
    expect(into.querySelector(".health[data-health='failed']")).not.toBeNull();
    // A key it cannot read stays the server's own text, never a guessed link.
    expect(within(into).getByText("Vault/elsewhere")).toBeInTheDocument();
    // Each step is a labelled row; nothing is drawn as an arrow between boxes.
    expect(within(nth(steps, 0)).getByText("Fired by")).toBeInTheDocument();
    expect(within(into).getByText("Writes into")).toBeInTheDocument();
  });

  it("leaves out a step with nothing in it", async () => {
    renderWithRouter(
      <Chain
        before={[{ label: "Fired by", items: [] }]}
        after={[{ label: "Writes into", items: [{ text: "Vault/elsewhere" }] }]}
      />,
    );
    const chain = await screen.findByRole("list", { name: "Where this sits" });
    expect(within(chain).queryByText("Fired by")).toBeNull();
    expect(within(chain).getAllByRole("listitem", { name: /./ })).toHaveLength(1);
  });

  it("draws nothing at all when every step is empty", () => {
    const { container } = renderWithRouter(
      <Chain before={[{ label: "Fired by", items: [] }]} after={[]} />,
    );
    expect(container.querySelector(".relations")).toBeNull();
  });
});
