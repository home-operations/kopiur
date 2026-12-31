import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type {
  MaintenanceRow,
  PolicyRow,
  ReplicationsView,
  RepositorySummary,
  RestoreRow,
  ScheduleRow,
} from "../api/types";
import { bodyRows, jsonResponse, mockApi, mountApp } from "../test-utils";

/**
 * The name filter every list carries. One suite over the six lists filtered in
 * the browser, so none of them can drift: each has an object named `nas-…` in
 * `media` and one named `db-…` in `prod`.
 */

const policy = (namespace: string, name: string): PolicyRow => ({
  readinessMode: "reconciled",
  namespace,
  name,
  repositories: [`Repository/${namespace}/store`],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastSuccessfulSnapshot: "2026-09-09T02:04:00Z",
  lastVerified: null,
  activeSnapshotCount: 3,
});

const schedule = (namespace: string, name: string): ScheduleRow => ({
  readinessMode: "reconciled",
  namespace,
  name,
  policy: "nightly",
  policySelector: null,
  cron: "H 2 * * *",
  timezone: null,
  suspended: false,
  lastFire: "2026-09-09T02:17:00Z",
  nextFire: "2026-09-10T02:17:00Z",
  lastSnapshot: null,
  gates: [],
  consecutiveFailures: 0,
});

const restore = (namespace: string, name: string): RestoreRow => ({
  namespace,
  name,
  phase: "completed",
  sourceKind: "SnapshotRef",
  targetKind: "PvcRef",
  repository: `Repository/${namespace}/store`,
  kopiaSnapshotId: "k1",
  startTime: "2026-09-10T12:00:00Z",
  endTime: null,
  bytesRestored: 4096,
  filesRestored: 12,
  claims: [],
});

const track = { lastRunAt: null, nextScheduledAt: null, consecutiveFailures: 0 };
const maintenance = (namespace: string, name: string): MaintenanceRow => ({
  readinessMode: "reconciled",
  namespace,
  name,
  repository: `Repository/${namespace}/store`,
  owner: null,
  managedByRepository: true,
  quick: track,
  full: track,
  manualRun: null,
});

const repository = (namespace: string, name: string): RepositorySummary => ({
  kind: "Repository",
  kindPath: "repository",
  name,
  namespace,
  health: "healthy",
  mode: "ReadWrite",
  serverBacked: false,
  suspended: false,
});

const replications: ReplicationsView = {
  repository: [
    {
      namespace: "media",
      name: "nas-sync",
      source: "Repository/media/store",
      destinationBackend: "S3",
      cron: "0 5 * * *",
      suspended: false,
      phase: "succeeded",
      lastReplicated: null,
    },
  ],
  snapshot: [
    {
      namespace: "prod",
      name: "db-copy",
      source: "Repository/prod/store",
      destination: "ClusterRepository/shared",
      cron: "0 3 * * *",
      suspended: false,
      phase: "succeeded",
      lastReplicated: null,
    },
  ],
};

const two = <Row,>(row: (namespace: string, name: string) => Row, suffix: string) => [
  row("media", `nas-${suffix}`),
  row("prod", `db-${suffix}`),
];

const LISTS = [
  {
    path: "/repositories",
    api: "/api/v1/repositories",
    table: "Repositories",
    body: two(repository, "repo"),
  },
  { path: "/policies", api: "/api/v1/policies", table: "Policies", body: two(policy, "policy") },
  { path: "/schedules", api: "/api/v1/schedules", table: "Schedules", body: two(schedule, "cron") },
  { path: "/restores", api: "/api/v1/restores", table: "Restores", body: two(restore, "restore") },
  {
    path: "/maintenance",
    api: "/api/v1/maintenance",
    table: "Maintenance",
    body: two(maintenance, "maint"),
  },
  { path: "/replications", api: "/api/v1/replications", table: "Replications", body: replications },
] as const;

const names = (table: HTMLElement) =>
  bodyRows(table).map((row) => row.querySelector("a.row-link")?.textContent);

describe.each(LISTS)("the name filter on $path", ({ path, api, table, body }) => {
  const list = () => screen.findByRole("table", { name: table });
  const field = () => screen.getByRole("searchbox", { name: /^Filter .* by name$/ });
  const count = () =>
    within(screen.getByRole("region", { name: "Filters" })).getByRole("status").textContent;

  it("filters as it is typed, on the name, and says how many are left", async () => {
    mockApi({ [api]: jsonResponse(body) });
    const { router } = mountApp(path);
    expect(names(await list())).toHaveLength(2);
    // Nothing to say while nothing is filtered out.
    expect(count()).toBe("");

    await userEvent.type(field(), "NAS");
    await waitFor(async () => {
      expect(names(await list())).toEqual([expect.stringMatching(/^nas-/)]);
    });
    expect(count()).toBe("1 of 2");
    // The filter is the URL's, so the filtered list is a link.
    expect(router.state.location.search).toMatchObject({ q: "NAS" });
  });

  it("matches the namespace too, and reads the filter from a shared link", async () => {
    mockApi({ [api]: jsonResponse(body) });
    mountApp(`${path}?q=prod`);
    expect(names(await list())).toEqual([expect.stringMatching(/^db-/)]);
    expect(field()).toHaveValue("prod");
    expect(count()).toBe("1 of 2");
  });

  it("says nothing matches, and Clear filters brings every row back", async () => {
    mockApi({ [api]: jsonResponse(body) });
    const { router } = mountApp(`${path}?q=zzz&sort=-nothing`);
    expect(await screen.findByText(`No ${table.toLowerCase()} match`)).toBeInTheDocument();
    expect(count()).toBe("0 of 2");
    expect(screen.queryByRole("table", { name: table })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    expect(names(await list())).toHaveLength(2);
    expect(field()).toHaveValue("");
    // Only the filter went: whatever else the link carried is kept.
    expect(router.state.location.search).toEqual({ sort: "-nothing" });
  });

  it("empties the field with its own clear button, and with Escape", async () => {
    mockApi({ [api]: jsonResponse(body) });
    mountApp(`${path}?q=nas`);
    await list();
    await userEvent.click(screen.getByRole("button", { name: "Clear the name filter" }));
    await waitFor(async () => {
      expect(names(await list())).toHaveLength(2);
    });

    await userEvent.type(field(), "db{Escape}");
    expect(field()).toHaveValue("");
    expect(names(await list())).toHaveLength(2);
  });

  it("keeps the toolbar above an empty list and puts no paragraph over the table", async () => {
    mockApi({ [api]: jsonResponse(body) });
    mountApp(path);
    const drawn = await list();
    const toolbar = screen.getByRole("region", { name: "Filters" });
    expect(toolbar.compareDocumentPosition(drawn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // Filters and the Columns menu are one row; nothing is written above it.
    expect(within(toolbar).getByRole("button", { name: /^Columns/ })).toBeInTheDocument();
    expect(document.querySelector("#main .page__prose")).toBeNull();
    expect(document.querySelector(".ledger-tools")).toBeNull();
  });
});
