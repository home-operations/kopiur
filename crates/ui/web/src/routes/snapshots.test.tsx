import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { Page, SnapshotRow } from "../api/types";
import {
  bodyRows,
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  nth,
  pickOption,
  problemResponse,
  typeOption,
} from "../test-utils";

function row(over: Partial<SnapshotRow> = {}): SnapshotRow {
  return {
    namespace: "media",
    name: "nightly-29",
    phase: "succeeded",
    origin: "scheduled",
    policy: "nightly",
    repository: "media/nas",
    kopiaSnapshotId: "k9f2",
    identity: "kopiur@media:/data",
    startTime: "2026-09-09T01:00:00Z",
    endTime: "2026-09-09T01:04:00Z",
    sizeBytes: 987654321,
    bytesNew: null,
    filesTotal: 12045,
    filesFailed: null,
    pinned: false,
    deletionPolicy: "Delete",
    copiedFrom: null,
    ...over,
  };
}

function page(items: SnapshotRow[], over: Partial<Page<SnapshotRow>> = {}): Page<SnapshotRow> {
  return { items, total: items.length, offset: 0, limit: 50, ...over };
}

function list() {
  return screen.findByRole("table", { name: "Snapshots" });
}

/**
 * The MOST RECENT URL the list requested.
 *
 * The most recent, not the first: a filter round-trip re-requests, and reading
 * the initial unfiltered load would pass whatever the form did.
 */
function snapshotRequest(): string {
  const paths = calledPaths().filter((url) => url.startsWith("/api/v1/snapshots"));
  const path = paths.at(-1);
  if (path === undefined) {
    throw new Error(`no /snapshots request was made; got ${calledPaths().join(", ")}`);
  }
  return path;
}

describe("Snapshots list", () => {
  it("lists the rows the server returned, scoped by the shell's namespace", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row(), row({ name: "nightly-28" })])) });
    mountApp("/snapshots?namespace=media");
    expect(bodyRows(await list())).toHaveLength(2);
    expect(snapshotRequest()).toContain("namespace=media");
  });

  it("opens each row in the resource drawer, on the list itself", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    mountApp("/snapshots");
    expect((await screen.findByRole("link", { name: "nightly-29" })).getAttribute("href")).toMatch(
      /^\/snapshots\?inspect=snapshot%2Fmedia%2Fnightly-29$/,
    );
  });

  it("sends every filter the URL carries, with the server's own parameter names", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    mountApp(
      "/snapshots?namespace=media&repository=nas&repositoryKind=repository&repositoryNamespace=media&policy=nightly&origin=scheduled&phase=succeeded",
    );
    await list();
    const request = snapshotRequest();
    for (const expected of [
      "namespace=media",
      "repository=nas",
      "repositoryKind=repository",
      "repositoryNamespace=media",
      "policy=nightly",
      "origin=scheduled",
      "phase=succeeded",
    ]) {
      expect(request).toContain(expected);
    }
  });

  it("takes several values per filter, comma-separated, with no kind or namespace field beside the repository", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(page([row()])),
      "/api/v1/repositories": jsonResponse([
        {
          kind: "Repository",
          kindPath: "repository",
          name: "nas",
          namespace: "media",
          health: "healthy",
          mode: "direct",
          serverBacked: false,
          suspended: false,
        },
        {
          kind: "ClusterRepository",
          kindPath: "cluster-repository",
          name: "shared",
          health: "healthy",
          mode: "direct",
          serverBacked: false,
          suspended: false,
        },
      ]),
    });
    const { router } = mountApp("/snapshots?namespace=media");
    await list();
    const filters = screen.getByRole("form", { name: "Snapshot filters" });
    expect(within(filters).queryByText("Repository kind")).toBeNull();
    expect(within(filters).queryByText("Repository namespace")).toBeNull();
    expect(within(filters).queryByRole("button", { name: /^Namespace:/ })).toBeNull();
    const user = userEvent.setup();
    await pickOption(user, "Phase", "Failed", filters);
    await pickOption(user, "Phase", "Running", filters);
    await pickOption(user, "Repository", "nas", filters);
    await pickOption(user, "Repository", "shared", filters);
    // Applied as picked: no Apply button, and the open list survived each
    // change (the helper reuses it), so the bar was not rebuilt under it.
    expect(within(filters).queryByRole("button", { name: /Apply/ })).toBeNull();
    expect(screen.getByRole("dialog", { name: "Choose the repository" })).toBeInTheDocument();
    expect(router.state.location.search).toMatchObject({
      namespace: "media",
      phase: "failed,running",
      repository: "Repository/media/nas,ClusterRepository/shared",
    });
    expect(router.state.location.search).not.toHaveProperty("repositoryKind");
    expect(snapshotRequest()).toContain(
      `repository=${encodeURIComponent("Repository/media/nas,ClusterRepository/shared")}`,
    );
  });

  it("reads an older single-repository link as one qualified choice", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    const { router } = mountApp(
      "/snapshots?repository=nas&repositoryKind=repository&repositoryNamespace=infra",
    );
    await list();
    const filters = screen.getByRole("form", { name: "Snapshot filters" });
    expect(within(filters).getByRole("button", { name: "Repository: nas" })).toBeInTheDocument();
    // The link is sent as it is until something changes…
    expect(snapshotRequest()).toContain("repositoryNamespace=infra");
    const user = userEvent.setup();
    await pickOption(user, "Phase", "Failed", filters);
    // …and then it is written back in the qualified form.
    expect(router.state.location.search).toMatchObject({
      repository: "Repository/infra/nas",
      phase: "failed",
    });
    expect(router.state.location.search).not.toHaveProperty("repositoryNamespace");
  });

  it("sends the values of a list the server accepts and names the one it would refuse", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    mountApp("/snapshots?phase=failed,bogus");
    await list();
    expect(snapshotRequest()).toContain("phase=failed");
    expect(snapshotRequest()).not.toContain("bogus");
    expect(screen.getAllByText(/bogus/).length).toBeGreaterThan(0);
  });

  it("puts each filter in the address bar the moment it is chosen", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    const { router } = mountApp("/snapshots");
    await list();
    const user = userEvent.setup();
    await pickOption(user, "Phase", "Failed");
    await typeOption(user, "Policy", "nightly");
    // The URL is the state: the filter is in the address bar, so the view is a
    // link a colleague can open.
    expect(router.state.location.search).toMatchObject({ phase: "failed", policy: "nightly" });
    expect(snapshotRequest()).toContain("phase=failed");
  });

  it("offers Clear all only when a filter is set, and it keeps the shell's namespace", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    const { router } = mountApp("/snapshots?namespace=media");
    await list();
    expect(screen.queryByRole("link", { name: "Clear all" })).toBeNull();
    const user = userEvent.setup();
    await pickOption(user, "Origin", "Manual");
    await user.click(await screen.findByRole("link", { name: "Clear all" }));
    expect(router.state.location.search).toEqual({ namespace: "media" });
    expect(screen.getByRole("button", { name: "Origin: any origin" })).toBeInTheDocument();
  });

  it("keeps a filter value the server would refuse, says so, and does not send it", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row()])) });
    mountApp("/snapshots?phase=Succeeded");
    await list();
    // Not sent — the handler answers 400 for a value outside its vocabulary.
    expect(snapshotRequest()).not.toContain("phase=Succeeded");
    // But not silently dropped either: the page names the reader's own value.
    expect(screen.getByText(/which the operator would reject/)).toHaveTextContent("Succeeded");
  });

  it("renders an over-cap 422 as narrow-the-filter, with the filter bar still live", async () => {
    mockApi({
      "/api/v1/snapshots": problemResponse({
        type: "urn:kopiur:problem:list-too-large",
        title: "Unprocessable Entity",
        status: 422,
        detail: "9001 snapshots matched",
        what: "9001 snapshots matched, which is more than this kopiur-ui will assemble in one response (the cap is 5000).",
        why: "Rendering an unbounded list would hold the whole result set in memory.",
        fix: "filter by repository or policy",
        instance: "/api/v1/snapshots",
      }),
    });
    mountApp("/snapshots");
    expect(
      await screen.findByRole("heading", { name: /Too many snapshots to list/ }),
    ).toBeInTheDocument();
    expect(screen.getByText(/9001 snapshots matched/)).toBeInTheDocument();
    expect(screen.getByText(/filter by repository or policy/)).toBeInTheDocument();
    // The remedy is on the page, so the control that applies it must be too.
    expect(screen.getByRole("form", { name: "Snapshot filters" })).toBeInTheDocument();
    // It is not framed as a broken cluster.
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("renders a 403 as not permitted, with no retry to offer", async () => {
    mockApi({
      "/api/v1/snapshots": problemResponse(
        forbiddenProblem("list snapshots in media", "/api/v1/snapshots"),
      ),
    });
    mountApp("/snapshots?namespace=media");
    expect(await screen.findByText(/Not permitted to view snapshots/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("offers a retry on a gateway failure that carried no problem body", async () => {
    mockApi({
      "/api/v1/snapshots": new Response("<html>502</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/snapshots");
    expect(await screen.findByText(/Could not load snapshots/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("teaches what a snapshot is when there are none", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([])) });
    mountApp("/snapshots?namespace=media");
    // Queried by its heading, not by `role=status`: the skeleton is a status
    // region too, and it is what is on screen first.
    const heading = await screen.findByRole("heading", { name: "No snapshots in media" });
    const empty = heading.closest(".state");
    expect(empty).not.toBeNull();
    // The state teaches how a row comes to exist, rather than saying "nothing here".
    expect(empty).toHaveTextContent(/SnapshotSchedule/);
    expect(empty).toHaveTextContent(/catalog scan/);
  });

  it("announces the skeleton while the list is in flight", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/snapshots");
    const region = await screen.findByRole("region", { name: "Snapshots" });
    expect(within(region).getByRole("status", { busy: true })).toBeInTheDocument();
  });

  it("states the server's own window and pages forward from it", async () => {
    const rows = Array.from({ length: 20 }, (_, i) => row({ name: `nightly-${String(i)}` }));
    mockApi({
      "/api/v1/snapshots": jsonResponse(page(rows, { total: 137, offset: 20, limit: 20 })),
    });
    mountApp("/snapshots?offset=20&limit=20");
    await list();
    const pager = screen.getByRole("navigation", { name: "Snapshot pages" });
    expect(pager).toHaveTextContent("Showing 21–40 of 137");
    const next = within(pager).getByRole("link", { name: "Next" });
    expect(next).toHaveAttribute("href", expect.stringContaining("offset=40"));
    // Back to the first page drops the key rather than spelling `offset=0`:
    // the default is the absence, and the two must not both exist as URLs.
    const previous = within(pager).getByRole("link", { name: "Previous" });
    expect(previous).toHaveAttribute("href", "/snapshots?limit=20");
  });

  it("steps forward by the rows that arrived when the server returned fewer than asked", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(page([row()], { total: 137, offset: 20, limit: 20 })),
    });
    mountApp("/snapshots?offset=20&limit=20");
    await list();
    const pager = screen.getByRole("navigation", { name: "Snapshot pages" });
    expect(pager).toHaveTextContent("Showing 21–21 of 137");
    expect(within(pager).getByRole("link", { name: "Next" })).toHaveAttribute(
      "href",
      expect.stringContaining("offset=21"),
    );
  });

  it("asks the server for the order a header was sorted by, from the top", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(page([row()], { total: 137, offset: 50, limit: 50 })),
    });
    const { router } = mountApp("/snapshots?offset=50");
    const table = await list();
    expect(snapshotRequest()).not.toContain("sort=");
    await userEvent.setup().click(within(table).getByRole("button", { name: "Sort by Size" }));
    await waitFor(() => {
      expect(snapshotRequest()).toContain("sort=-size");
    });
    // A new order starts at its top, not on page two of the old one.
    expect(snapshotRequest()).not.toContain("offset=");
    expect(router.state.location.search).toEqual({ sort: "-size" });
  });

  it("keeps the order on every page, and never sends a sort the server does not know", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(page([row()], { total: 137, offset: 0, limit: 50 })),
    });
    mountApp("/snapshots?sort=-size");
    await list();
    expect(snapshotRequest()).toContain("sort=-size");
    expect(screen.getByRole("link", { name: "Next" })).toHaveAttribute(
      "href",
      expect.stringContaining("sort=-size"),
    );
    cleanup();
    mountApp("/snapshots?sort=identity");
    await list();
    expect(snapshotRequest()).not.toContain("sort=");
  });

  it("degrades to an empty state when the body is not a page at all", async () => {
    // Not hypothetical: a proxy, a sign-in page or a version skew can put
    // something else on this path, and indexing into it took the whole route to
    // the error boundary — a blank screen where an empty state belongs. The
    // shell's own test caught it, which is the only reason it did not ship.
    mockApi({ "/api/v1/snapshots": jsonResponse({ user: "alice", groups: [] }) });
    mountApp("/snapshots?namespace=media");
    expect(
      await screen.findByRole("heading", { name: "No snapshots in media" }),
    ).toBeInTheDocument();
  });

  it("says a bookmarked window is past the end rather than showing an empty list", async () => {
    // What a link saved before retention pruned rows looks like.
    mockApi({ "/api/v1/snapshots": jsonResponse(page([], { total: 12, offset: 200, limit: 50 })) });
    mountApp("/snapshots?offset=200");
    expect(
      await screen.findByRole("heading", { name: "This page is past the end of the list" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Back to the first page" })).toHaveAttribute(
      "href",
      "/snapshots",
    );
  });

  it("pages a past-end window as 0–0 of the total, with Previous back to rows that exist", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([], { total: 50, offset: 60, limit: 20 })) });
    mountApp("/snapshots?offset=60&limit=20");
    const pager = await screen.findByRole("navigation", { name: "Snapshot pages" });
    expect(pager).toHaveTextContent("Showing 0–0 of 50");
    expect(within(pager).queryByRole("link", { name: "Next" })).toBeNull();
    expect(within(pager).getByRole("link", { name: "Previous" })).toHaveAttribute(
      "href",
      expect.stringContaining("offset=30"),
    );
  });

  it("renders a phase this build has never seen as the raw string rather than crashing", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(page([row({ phase: { unknown: { raw: "Weird" } } })])),
    });
    mountApp("/snapshots");
    const first = nth(bodyRows(await list()), 0);
    expect(first.querySelector(".health")).toHaveTextContent("Weird");
    expect(first.querySelector(".health")).toHaveAttribute("data-health", "unknown");
  });

  it("draws no size chart: that lives in each snapshot's drawer", async () => {
    mockApi({
      "/api/v1/snapshots": jsonResponse(
        page([row(), row({ name: "nightly-28", endTime: "2026-09-08T01:04:00Z" })]),
      ),
    });
    mountApp("/snapshots");
    await list();
    expect(screen.queryByRole("figure")).toBeNull();
    expect(screen.queryByRole("region", { name: "Snapshot size over time" })).toBeNull();
  });
});
