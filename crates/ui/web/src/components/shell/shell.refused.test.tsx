import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import type { OverviewView } from "../../api/types";
import { jsonResponse, mockApi, mountApp, problemResponse } from "../../test-utils";
import { emptyOverview, quietPolicy, refreshProblem } from "../../testing/overviewFixtures";

afterEach(() => {
  document.body.innerHTML = "";
});

const quiet = {
  "/api/v1/repositories": jsonResponse([]),
  "/api/v1/schedules": jsonResponse([]),
  "/api/v1/restores": jsonResponse([]),
  "/api/v1/maintenance": jsonResponse([]),
  "/api/v1/replications": jsonResponse({ repository: [], snapshot: [] }),
  "/api/v1/snapshots": jsonResponse({ items: [], total: 0, offset: 0, limit: 10 }),
  "/api/v1/doctor": jsonResponse({ checks: [], ranAt: "2026-09-08T12:00:00Z" }),
};

const counted: OverviewView = {
  ...emptyOverview,
  kinds: emptyOverview.kinds.map((k) =>
    k.kind === "snapshotPolicy"
      ? { ...k, total: 4, byHealth: [{ health: "healthy" as const, count: 4 }] }
      : k,
  ),
};

/** Mount on good reads, then make the next read of `path` answer `code`. */
function failingLater(path: string, good: unknown) {
  let code: number | null = null;
  return {
    route: {
      [path]: () => (code === null ? jsonResponse(good) : problemResponse(refreshProblem(code))),
    },
    fail: (status: number) => {
      code = status;
    },
  };
}

describe("the sidebar's counts on a refresh that fails", () => {
  async function mount(status: number) {
    const overview = failingLater("/api/v1/overview", counted);
    mockApi({ ...quiet, "/api/v1/policies": jsonResponse([]), ...overview.route });
    const { client } = mountApp("/doctor");
    const nav = await screen.findByRole("navigation", { name: "Primary" });
    const link = await within(nav).findByRole("link", { name: "Policies", description: /4/ });
    overview.fail(status);
    await act(() => client.refetchQueries({ queryKey: ["overview"] }));
    return link;
  }

  it("keeps them through a 503", async () => {
    const link = await mount(503);
    expect(link.querySelector(".nav-item__count")).toHaveTextContent("4");
  });

  it("removes them when the refresh is refused", async () => {
    const link = await mount(403);
    await waitFor(() => {
      expect(link.querySelector(".nav-item__count")).toBeNull();
    });
    expect(link).not.toHaveAccessibleDescription(/4/);
  });
});

describe("the object search's results on a refresh that fails", () => {
  async function mount(status: number) {
    const policies = failingLater("/api/v1/policies", [{ ...quietPolicy, name: "app-data" }]);
    mockApi({ ...quiet, "/api/v1/overview": jsonResponse(emptyOverview), ...policies.route });
    const { client } = mountApp("/doctor");
    const user = userEvent.setup();
    await user.type(await screen.findByRole("searchbox", { name: "Find an object" }), "app");
    const results = await screen.findByRole("list", { name: "Search results" });
    await within(results).findByRole("link", { name: /app-data/ });
    policies.fail(status);
    await act(() => client.refetchQueries({ queryKey: ["policies"] }));
    return results;
  }

  it("keeps them through a 503", async () => {
    const results = await mount(503);
    expect(within(results).getByRole("link", { name: /app-data/ })).toBeInTheDocument();
  });

  it("removes them when the refresh is refused, and says policies could not be searched", async () => {
    const results = await mount(403);
    await waitFor(() => {
      expect(within(results).queryByRole("link", { name: /app-data/ })).toBeNull();
    });
    expect(results).toHaveTextContent(/policies could not be searched/i);
  });
});

describe("the namespace list on a refresh that fails", () => {
  async function mount(status: number) {
    const namespaces = failingLater("/api/v1/namespaces", [
      { name: "billing", objects: 3 },
      { name: "media", objects: 2 },
    ]);
    mockApi({
      ...quiet,
      "/api/v1/overview": jsonResponse(emptyOverview),
      "/api/v1/policies": jsonResponse([]),
      ...namespaces.route,
    });
    const { client, router } = mountApp("/doctor");
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Namespace: all namespaces" }));
    const panel = screen.getByRole("dialog", { name: "Choose a namespace" });
    await within(panel).findByRole("button", { name: /^media/ });
    namespaces.fail(status);
    await act(() => client.refetchQueries({ queryKey: ["namespaces"] }));
    return { panel, user, router };
  }

  it("keeps the namespaces through a 503", async () => {
    const { panel } = await mount(503);
    expect(within(panel).getByRole("button", { name: /^media/ })).toBeInTheDocument();
  });

  it("removes them when the refresh is refused, says why, and takes a typed name", async () => {
    const { panel, user, router } = await mount(403);
    await waitFor(() => {
      expect(within(panel).queryByRole("button", { name: /^media/ })).toBeNull();
    });
    // The list says it could not be read, rather than looking empty.
    expect(panel).toHaveTextContent("You may not list this here.");
    // A caller who may not list namespaces still knows the one they work in.
    await user.type(within(panel).getByRole("searchbox", { name: "Filter namespaces" }), "media");
    await user.keyboard("{Enter}");
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ namespace: "media" });
    });
  });
});
