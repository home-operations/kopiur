import { screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { Health, RepositorySummary } from "../api/types";
import { renderWithRouter as mount } from "../test-utils";
import { StatusCards } from "./StatusCards";
import { HEALTH_ORDER, countByHealth } from "./health";

const repo = (name: string, health: Health): RepositorySummary => ({
  kind: "Repository",
  kindPath: "repository",
  name,
  namespace: "media",
  health,
  mode: "ReadWrite",
  serverBacked: false,
  suspended: false,
});

const fleet = [
  repo("nas", "healthy"),
  repo("offsite", "healthy"),
  repo("cold", "failed"),
  repo("lab", "suspended"),
];

describe("countByHealth", () => {
  it("counts every lamp, with zero for the ones nothing is in", () => {
    expect(countByHealth(fleet)).toEqual({
      failed: 1,
      degraded: 0,
      pending: 0,
      unknown: 0,
      suspended: 1,
      healthy: 2,
    });
  });

  it("files a health this bundle has never seen under unknown, never under healthy", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const counts = countByHealth([repo("x", "archived" as Health)]);
    expect(counts.unknown).toBe(1);
    expect(counts.healthy).toBe(0);
    warn.mockRestore();
  });

  it("orders the strip worst first so the eye lands on what is lit", () => {
    expect(HEALTH_ORDER).toEqual([
      "failed",
      "degraded",
      "pending",
      "unknown",
      "suspended",
      "healthy",
    ]);
  });
});

describe("StatusCards", () => {
  it("renders one lamp link per health that has repositories, carrying the namespace", async () => {
    mount(<StatusCards repositories={fleet} namespace="media" />);
    const nav = await screen.findByRole("navigation", { name: "Repositories by health" });
    const links = within(nav).getAllByRole("link");
    expect(links).toHaveLength(new Set(fleet.map((r) => r.health)).size);
    const failed = within(nav).getByRole("link", { name: "1 failed repository" });
    expect(failed).toHaveAttribute("href", "/repositories?namespace=media&health=failed");
    expect(failed.querySelector(".health")).toHaveAttribute("data-health", "failed");
    expect(failed.querySelector("svg")).not.toBeNull();
    expect(within(nav).getByRole("link", { name: "2 healthy repositories" })).toHaveAttribute(
      "href",
      "/repositories?namespace=media&health=healthy",
    );
    // A health nothing is in takes no room: a row of zeros is nothing to read.
    expect(within(nav).queryByRole("link", { name: /^0 / })).toBeNull();
  });

  it("keeps the health the list is filtered to, at zero too: it is the way back", async () => {
    mount(<StatusCards repositories={fleet} namespace="media" active="degraded" />);
    const nav = await screen.findByRole("navigation", { name: "Repositories by health" });
    const lit = within(nav).getByRole("link", {
      name: "0 degraded repositories, shown — select again to show all",
    });
    expect(lit).toHaveAttribute("href", "/repositories?namespace=media");
    expect(lit.closest("li")).toHaveAttribute("data-empty", "true");
  });

  it("keeps the list's name filter on every lamp", async () => {
    mount(<StatusCards repositories={fleet} namespace={undefined} query="nas" />);
    const nav = await screen.findByRole("navigation", { name: "Repositories by health" });
    expect(within(nav).getByRole("link", { name: "1 failed repository" })).toHaveAttribute(
      "href",
      "/repositories?q=nas&health=failed",
    );
  });

  it("omits the namespace from the links when the scope is cluster-wide", async () => {
    mount(<StatusCards repositories={fleet} namespace={undefined} />);
    const nav = await screen.findByRole("navigation", { name: "Repositories by health" });
    expect(within(nav).getByRole("link", { name: "1 failed repository" })).toHaveAttribute(
      "href",
      "/repositories?health=failed",
    );
  });

  it("turns the lamp the list is filtered to into the way back to all of them", async () => {
    mount(<StatusCards repositories={fleet} namespace="media" active="failed" />);
    const nav = await screen.findByRole("navigation", { name: "Repositories by health" });
    const failed = within(nav).getByRole("link", {
      name: "1 failed repository, shown — select again to show all",
    });
    expect(failed).toHaveAttribute("href", "/repositories?namespace=media");
    expect(failed).toHaveAttribute("aria-current", "true");
    expect(within(nav).getByRole("link", { name: "2 healthy repositories" })).toHaveAttribute(
      "href",
      "/repositories?namespace=media&health=healthy",
    );
  });
});
