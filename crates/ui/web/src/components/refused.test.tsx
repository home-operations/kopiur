import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import type { PolicyDetail } from "../api/types";
import { serverReport } from "../testing/doctorFixture";
import { repositories } from "../testing/overviewFixtures";
import {
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  problemResponse,
  renderWithClient,
} from "../test-utils";
import { FIXTURE_GRAPH } from "./topology/fixture";
import { type ReadLike, visibleData } from "./readState";
import { PolicyField } from "./ResourceFields";

/**
 * A 403 on a refresh means the caller may no longer see what is on screen.
 * `QueryState` replaces the table — but anything a route drew from the same
 * read *beside* the table (a verdict, counts, cards, a drawer's pills, a
 * picker's options) must go too, or the refusal is only half honoured.
 */
function refusedAfterFirst(path: string, first: unknown) {
  let refused = false;
  return {
    route: () =>
      refused ? problemResponse(forbiddenProblem(`read ${path}`, path)) : jsonResponse(first),
    refuse: () => {
      refused = true;
    },
  };
}

describe("visibleData", () => {
  const read = (over: Partial<ReadLike<string[]>>): ReadLike<string[]> => ({
    isError: false,
    error: null,
    data: undefined,
    dataUpdatedAt: 0,
    ...over,
  });
  const problem = (status: number) => ({ problem: { ...forbiddenProblem("x", "/x"), status } });

  it("is the answer while it may be shown", () => {
    expect(visibleData(read({ data: ["a"] }))).toEqual(["a"]);
    // A refresh that merely failed: the last answer is old, not forbidden.
    expect(visibleData(read({ data: ["a"], isError: true, error: problem(503) }))).toEqual(["a"]);
  });

  it("is nothing once the read is refused or the thing is gone, whatever is cached", () => {
    expect(visibleData(read({ data: ["a"], isError: true, error: problem(403) }))).toBeUndefined();
    expect(visibleData(read({ data: ["a"], isError: true, error: problem(404) }))).toBeUndefined();
    expect(visibleData(read({}))).toBeUndefined();
  });
});

describe("a refresh that is refused takes everything drawn from that read with it", () => {
  it("topology: the verdict, its counts and the legend", async () => {
    const graph = refusedAfterFirst("/api/v1/graph", FIXTURE_GRAPH);
    mockApi({ "/api/v1/graph": graph.route });
    const { client } = mountApp("/topology");
    await screen.findByRole("region", { name: "What the lines mean" });
    expect(document.querySelector(".verdict")).not.toBeNull();
    graph.refuse();
    await act(() => client.refetchQueries({ queryKey: ["graph"] }));
    await waitFor(() => {
      expect(document.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    });
    expect(document.querySelector(".verdict")).toBeNull();
    expect(screen.queryByText(/repositories ·/)).toBeNull();
    expect(screen.queryByRole("region", { name: "What the lines mean" })).toBeNull();
  });

  it("repositories: the health cards", async () => {
    const list = refusedAfterFirst("/api/v1/repositories", repositories);
    mockApi({ "/api/v1/repositories": list.route });
    const { client } = mountApp("/repositories");
    await screen.findByRole("navigation", { name: "Repositories by health" });
    list.refuse();
    await act(() => client.refetchQueries({ queryKey: ["repositories"] }));
    await waitFor(() => {
      expect(document.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    });
    expect(screen.queryByRole("navigation", { name: "Repositories by health" })).toBeNull();
  });

  it("doctor: the summary over the report", async () => {
    const report = refusedAfterFirst("/api/v1/doctor", serverReport);
    mockApi({ "/api/v1/doctor": report.route });
    const { client } = mountApp("/doctor");
    await waitFor(() => {
      expect(document.querySelector(".doctor-head .verdict")).not.toBeNull();
    });
    report.refuse();
    await act(() => client.refetchQueries({ queryKey: ["doctor"] }));
    await waitFor(() => {
      expect(document.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    });
    expect(document.querySelector(".doctor-head .verdict")).toBeNull();
  });

  it("the policy drawer: the pills it drew from the repositories it may no longer list", async () => {
    const policy: PolicyDetail = {
      row: {
        readinessMode: "reconciled",
        namespace: "media",
        name: "photos",
        repositories: ["Repository/media/nas"],
        missingRepositories: [],
        notVisibleRepositories: [],
        health: "healthy",
        multiRepo: false,
        suspended: false,
        activeSnapshotCount: 1,
      },
      sources: [],
      verification: [],
      schedules: [],
      recentSnapshots: [],
      gates: [],
      conditions: [],
    };
    const list = refusedAfterFirst("/api/v1/repositories", repositories);
    mockApi({
      "/api/v1/policies": jsonResponse([policy.row]),
      "/api/v1/policies/media/photos": jsonResponse(policy),
      "/api/v1/repositories": list.route,
      "/api/v1/graph": jsonResponse(FIXTURE_GRAPH),
    });
    const { client } = mountApp("/policies?inspect=snapshot-policy/media/photos");
    const dialog = await screen.findByRole("dialog", { name: /photos/ });
    const chain = () => dialog.querySelector(".chain");
    await waitFor(() => {
      expect(chain()?.querySelector("[data-health]")).not.toBeNull();
    });
    list.refuse();
    await act(() => client.refetchQueries({ queryKey: ["repositories"] }));
    await waitFor(() => {
      expect(chain()?.querySelector("[data-health]") ?? null).toBeNull();
    });
  });

  it("a picker: the options it listed", async () => {
    const list = refusedAfterFirst("/api/v1/policies", [
      {
        namespace: "media",
        name: "photos",
        repositories: [],
        multiRepo: false,
        suspended: false,
        readinessMode: "reconciled",
      },
    ]);
    mockApi({ "/api/v1/policies": list.route });
    function Field() {
      const [value, setValue] = useState<string[]>([]);
      return (
        <PolicyField
          id="p"
          label="Policy"
          emptyLabel="any policy"
          value={value}
          onChange={setValue}
        />
      );
    }
    const { client } = renderWithClient(<Field />);
    const user = userEvent.setup();
    await user.click(await screen.findByLabelText(/^Policy/));
    const panel = screen.getByRole("dialog", { name: "Choose the policy" });
    await within(panel).findByRole("button", { name: /photos/ });
    list.refuse();
    await act(() => client.refetchQueries({ queryKey: ["policies"] }));
    await waitFor(() => {
      expect(within(panel).queryByRole("button", { name: /photos/ })).toBeNull();
    });
    expect(within(panel).getByRole("alert")).toHaveTextContent(/Could not load policies/);
  });
});
