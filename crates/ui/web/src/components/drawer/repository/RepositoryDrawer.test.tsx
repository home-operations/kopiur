import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../../../api/problem";
import {
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  notifications,
  problemResponse,
} from "../../../test-utils";
import {
  clusterDetail,
  detail,
  drawer,
  foot,
  meWith,
  NAS,
  openTab,
  receipt,
  SHARED,
  sentBody,
} from "./RepositoryDrawer.test-utils";

beforeEach(() => {
  problemBanner.dismiss();
});

describe("Repository drawer", () => {
  it("reads with the kindPath segment and the repository's own namespace", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    await screen.findByRole("status", { name: "Repository verdict" });
    expect(calledPaths()).toContain("/api/v1/repositories/repository/nas?namespace=media");
    await foot();
    // The capability review is namespace-scoped, so it must be asked for the
    // namespace the object lives in (addenda item 17).
    await waitFor(() => {
      expect(calledPaths()).toContain("/api/v1/me?namespace=media");
    });
  });

  it("answers 'is this repository healthy, and why not' at the top", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    const verdict = await screen.findByRole("status", { name: "Repository verdict" });
    expect(verdict).toHaveTextContent("Degraded");
    expect(verdict).toHaveTextContent("reached directly by every mover");
    const gates = screen.getByRole("region", { name: "Gates holding this repository" });
    expect(gates).toHaveTextContent("PrivilegedMoverNotPermitted");
    expect(gates).toHaveTextContent("has not opted in to privileged movers");
    const stats = (await drawer()).querySelector('dl[aria-label="Repository nas at a glance"]');
    expect(stats).toHaveTextContent("412");
  });

  it("opens on Storage and keeps the rest a tab away", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    const panel = await drawer();
    const tabs = await within(panel).findByRole("tablist", { name: "About this repository" });
    expect(
      within(tabs)
        .getAllByRole("tab")
        .map((t) => t.textContent),
    ).toEqual(["Overview", "Maintenance", "Details"]);
    expect(within(panel).getByRole("tabpanel", { name: "Overview" })).toBeInTheDocument();
  });

  it("shows the catalog, probe, seed and conditions the server reported", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    expect(
      within(await openTab("Overview")).getByRole("region", { name: "Seed" }),
    ).toHaveTextContent("ClusterRepository/shared");
    const catalog = await openTab("Overview");
    expect(within(catalog).getByRole("region", { name: "Catalog" })).toHaveTextContent("12");
    expect(within(catalog).getByRole("region", { name: "Health probe" })).toHaveTextContent("4");
    const conditions = await openTab("Details");
    expect(within(conditions).getByRole("table", { name: "Conditions" })).toHaveTextContent(
      "ProbeFailing",
    );
  });

  it("renders the never-written fields as 'not reported' rather than blank or zero", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    const storage = within(await openTab("Overview")).getByRole("region", { name: "Storage" });
    expect(within(storage).getByText("not reported")).toBeInTheDocument();
    // Both maintenance tracks' next run, likewise.
    const maintenance = within(await openTab("Maintenance")).getByRole("region", {
      name: "Maintenance",
    });
    expect(within(maintenance).getAllByText("not reported")).toHaveLength(2);
  });

  it("asks about a ClusterRepository with no namespace at all", async () => {
    mockApi({ "/api/v1/repositories/cluster-repository/shared": jsonResponse(clusterDetail) });
    mountApp(SHARED);
    await screen.findByRole("status", { name: "Repository verdict" });
    expect(calledPaths()).toContain("/api/v1/repositories/cluster-repository/shared");
    // `patchClusterRepositories` is reviewed cluster-scoped whatever namespace
    // is asked, so the review must carry none.
    await foot();
    await waitFor(() => {
      expect(calledPaths()).toContain("/api/v1/me");
    });
  });

  it("disables an action the caller may not perform and says why, rather than hiding it", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/me": meWith({}),
    });
    mountApp(NAS);
    const bar = await foot();
    const suspend = await within(bar).findByRole("button", { name: /Suspend/ });
    await waitFor(() => {
      expect(suspend).toHaveAttribute("aria-disabled", "true");
    });
    expect(suspend).toHaveAttribute(
      "data-reason",
      expect.stringContaining("is not permitted for alice in namespace media"),
    );
    expect(within(bar).getByRole("button", { name: /Scan catalog/ })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("suspends with the kindPath as the kind, and renders the receipt's note", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/actions/suspend": jsonResponse(receipt),
    });
    mountApp(NAS);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /Suspend/ }));
    // The confirmation says what suspending does before it is done.
    const confirm = within(bar).getByRole("dialog", { name: "Suspend" });
    expect(confirm).toHaveTextContent("spec.suspend");
    expect(confirm).toHaveTextContent("restores");
    await user.click(within(confirm).getByRole("button", { name: "Suspend nas" }));

    expect(await within(await notifications()).findByText(/is now suspended/)).toBeInTheDocument();
    expect(sentBody("/api/v1/actions/suspend")).toEqual({
      kind: "repository",
      name: "nas",
      suspend: true,
      namespace: "media",
    });
  });

  it("sends the namespace a Repository catalog scan requires", async () => {
    // `ScanCatalogBody` needs `namespace` for a Repository — without it the
    // handler answers 400 (addenda item 23).
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/actions/scan-catalog": jsonResponse({ ...receipt, note: null }),
    });
    mountApp(NAS);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /Scan catalog/ }));
    const confirm = within(bar).getByRole("dialog", { name: "Scan catalog" });
    await user.click(within(confirm).getByRole("button", { name: "Request a scan" }));
    expect(
      await within(await notifications()).findByText(/Scan the catalog of .*nas requested/),
    ).toBeInTheDocument();
    expect(sentBody("/api/v1/actions/scan-catalog")).toEqual({
      kind: "repository",
      name: "nas",
      namespace: "media",
    });
  });

  it("says why a maintenance run cannot be asked for when nothing governs the repository", async () => {
    mockApi({ "/api/v1/repositories/cluster-repository/shared": jsonResponse(clusterDetail) });
    mountApp(SHARED);
    const run = await within(await foot()).findByRole("button", { name: /Run maintenance/ });
    expect(run).toHaveAttribute("aria-disabled", "true");
    expect(run).toHaveAttribute(
      "data-reason",
      expect.stringContaining("No Maintenance resource governs shared"),
    );
  });

  it("renders a refused action as the problem's what, why and fix", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/actions/suspend": problemResponse(
        forbiddenProblem("Suspending was refused.", "/api/v1/actions/suspend"),
      ),
    });
    mountApp(NAS);
    const user = userEvent.setup();
    const bar = await foot();
    await user.click(await within(bar).findByRole("button", { name: /Suspend/ }));
    await user.click(within(bar).getByRole("button", { name: "Suspend nas" }));
    const alerts = await screen.findAllByRole("alert");
    expect(alerts.map((a) => a.textContent).join(" ")).toContain("Suspending was refused.");
  });

  it("says in the head how many browse sessions hold the repository open", async () => {
    mockApi({ "/api/v1/repositories/repository/nas": jsonResponse(detail) });
    mountApp(NAS);
    const panel = await drawer();
    const note = await within(panel).findByRole("note", { name: "Browse sessions" });
    expect(note).toHaveTextContent(
      "1 browse session is running with this repository's credentials mounted",
    );
    // In the head, not behind a tab: it is the thing to notice.
    expect(note.closest(".drawer__head")).not.toBeNull();
  });

  it("says nothing about sessions in the head when none is running", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse({ ...detail, sessions: [] }),
    });
    mountApp(NAS);
    const panel = await drawer();
    await within(panel).findByRole("status", { name: "Repository verdict" });
    expect(within(panel).queryByRole("note", { name: "Browse sessions" })).toBeNull();
  });

  it("stops a browse session, judged in the namespace the session Job runs in", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/repositories/repository/nas/session": new Response(null, { status: 204 }),
    });
    mountApp(NAS);
    const user = userEvent.setup();
    const sessions = await openTab("Details");
    await user.click(await within(sessions).findByRole("button", { name: /Stop session/ }));
    // 204 with no body; the client must not try to parse one (addenda item 18).
    expect(calledPaths()).toContain(
      "/api/v1/repositories/repository/nas/session?namespace=media&sessionNamespace=media",
    );
  });

  it("renders the not-permitted state for a refused read", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": problemResponse(
        forbiddenProblem("The repository was refused.", "/api/v1/repositories/repository/nas"),
      ),
    });
    mountApp(NAS);
    const panel = await drawer();
    expect(await within(panel).findByRole("alert")).toHaveTextContent(
      "The repository was refused.",
    );
    expect(panel.querySelector('[data-state="not-permitted"]')).not.toBeNull();
  });

  it("shows a skeleton while the repository loads", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp(NAS);
    const panel = await drawer();
    expect(await within(panel).findByRole("status", { busy: true })).toBeInTheDocument();
  });

  it("goes back to the first tab when it walks to another resource", async () => {
    mockApi({
      "/api/v1/repositories/repository/nas": jsonResponse(detail),
      "/api/v1/repositories/cluster-repository/shared": jsonResponse(clusterDetail),
    });
    const { router } = mountApp(NAS);
    await openTab("Details");
    await router.navigate({ to: "/doctor", search: { inspect: "cluster-repository/shared" } });
    const panel = await drawer();
    await within(panel).findByRole("status", { name: "Repository verdict" });
    expect(within(panel).getByRole("tab", { name: "Overview" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });
});
