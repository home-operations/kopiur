import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { ActionReceipt, RestoreBody, RestoreRow } from "../api/types";
import {
  bodyRows,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  meWith,
  mockApi,
  mountApp,
  nth,
  problemResponse,
  sentBody,
  typeOption,
} from "../test-utils";

const RESTORE = "/api/v1/actions/restore";

const rows: RestoreRow[] = [
  {
    namespace: "media",
    name: "recover-db",
    phase: "restoring",
    sourceKind: "SnapshotRef",
    targetKind: "PvcRef",
    repository: "Repository/media/nas",
    kopiaSnapshotId: "k123",
    startTime: "2026-09-10T12:00:00Z",
    endTime: null,
    bytesRestored: 4096,
    filesRestored: 12,
    claims: [{ pvc: "data", phase: "Restoring", message: null }],
  },
  {
    namespace: "media",
    name: "failed-one",
    phase: "failed",
    sourceKind: "FromPolicy",
    targetKind: "Pvc",
    repository: null,
    kopiaSnapshotId: null,
    startTime: null,
    endTime: null,
    bytesRestored: null,
    filesRestored: null,
    claims: [],
  },
];

function table() {
  return screen.findByRole("table", { name: "Restores" });
}

describe("Restores", () => {
  it("lists each restore with its route and the counters it actually publishes", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows) });
    mountApp("/restores?namespace=media");
    const body = bodyRows(await table());
    expect(body).toHaveLength(2);
    expect(nth(body, 0)).toHaveTextContent("SnapshotRef");
    expect(nth(body, 0)).toHaveTextContent("PvcRef");
    expect(nth(body, 0)).toHaveTextContent("4.0 KiB");
    expect(nth(body, 0)).toHaveTextContent("12 files");
    // No percentage anywhere: there is no total on the wire to divide by.
    expect(nth(body, 0)).not.toHaveTextContent("%");
  });

  it("never reads a failed restore as healthy, and never a missing phase as pending", async () => {
    mockApi({
      "/api/v1/restores": jsonResponse([...rows, { ...nth(rows, 0), name: "unseen", phase: null }]),
    });
    mountApp("/restores?namespace=media");
    const body = bodyRows(await table());
    expect(nth(body, 0).querySelector(".health")).toHaveAttribute("data-health", "pending");
    expect(nth(body, 1).querySelector(".health")).toHaveAttribute("data-health", "failed");
    const unseen = nth(body, 2);
    expect(unseen.querySelector(".health")).toHaveAttribute("data-health", "unknown");
    expect(unseen).toHaveTextContent("Not reconciled");
  });

  it("renders a phase this bundle has never seen as the operator's own word", async () => {
    mockApi({
      "/api/v1/restores": jsonResponse([
        { ...nth(rows, 0), phase: { unknown: { raw: "Quiescing" } } },
      ]),
    });
    mountApp("/restores?namespace=media");
    const body = bodyRows(await table());
    expect(nth(body, 0)).toHaveTextContent("Quiescing");
    expect(nth(body, 0).querySelector(".health")).toHaveAttribute("data-health", "unknown");
  });

  it("opens a row in the resource drawer, keeping the scope", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows) });
    mountApp("/restores?namespace=media");
    const body = bodyRows(await table());
    expect(
      within(nth(body, 0)).getByRole("link", { name: "recover-db" }).getAttribute("href"),
    ).toMatch(/namespace=media.*inspect=restore%2Fmedia%2Frecover-db$/);
  });

  it("creates a restore from the page's namespace, with overwrite said explicitly", async () => {
    mockApi({
      "/api/v1/restores": jsonResponse(rows),
      [RESTORE]: jsonResponse({
        kind: "Restore",
        created: [{ namespace: "media", name: "recover-db" }],
        requestedAt: null,
        note: null,
      } satisfies ActionReceipt),
    });
    mountApp("/restores?namespace=media");
    const user = userEvent.setup();
    const trigger = await screen.findByRole("button", { name: "Restore" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Overwrite them/ }));
    await user.click(screen.getByRole("button", { name: "Create the restore" }));
    const expected: RestoreBody = {
      namespace: "media",
      source: { snapshotRef: { name: "nightly-1" } },
      target: { pvcRef: { name: "data" } },
      overwrite: true,
    };
    expect(sentBody(RESTORE)).toEqual(expected);
  });

  it("creates a restore from all namespaces, in the namespace the form is given", async () => {
    mockApi({
      "/api/v1/restores": jsonResponse(rows),
      [RESTORE]: jsonResponse({
        kind: "Restore",
        created: [{ namespace: "billing", name: "recover-db" }],
        requestedAt: null,
        note: null,
      } satisfies ActionReceipt),
    });
    mountApp("/restores");
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Restore" }));
    // No scope to inherit: the form asks where, and creates there.
    await typeOption(user, "Namespace", "billing");
    await typeOption(user, "Snapshot", "nightly-1");
    await user.type(screen.getByLabelText("Claim name"), "data");
    await user.click(screen.getByRole("radio", { name: /Leave/ }));
    const create = screen.getByRole("button", { name: "Create the restore" });
    await waitFor(() => {
      expect(create).not.toHaveAttribute("aria-disabled");
    });
    await user.click(create);
    expect(sentBody(RESTORE)).toMatchObject({
      namespace: "billing",
      target: { pvcRef: { name: "data" } },
      overwrite: false,
    });
  });

  it("offers the create control under all namespaces too, beside the filter", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows) });
    mountApp("/restores");
    await table();
    const toolbar = screen.getByRole("region", { name: "Filters" });
    expect(within(toolbar).getByRole("button", { name: "Restore" })).toBeInTheDocument();
    // No "scope this page to a namespace first": the dialog asks for one.
    expect(document.body).not.toHaveTextContent("Scope this page to a namespace");
  });

  it("keeps the create control visible and explained without createRestores", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows), "/api/v1/me": meWith({}) });
    mountApp("/restores?namespace=media");
    const trigger = await screen.findByRole("button", { name: "Restore" });
    await waitFor(() => {
      expect(trigger).toHaveAttribute("aria-disabled", "true");
    });
    expect(trigger).toHaveAttribute(
      "data-reason",
      expect.stringContaining("Restore is not permitted"),
    );
  });

  it("teaches what a restore is when there are none", async () => {
    mockApi({ "/api/v1/restores": jsonResponse([]) });
    mountApp("/restores?namespace=prod");
    const region = await screen.findByRole("region", { name: "Restores" });
    const title = await within(region).findByText("No restores in prod");
    expect(title.closest('[role="status"]')).toHaveTextContent("names a snapshot and the claim");
  });

  it("renders the not-permitted state for a 403 and offers no retry", async () => {
    mockApi({
      "/api/v1/restores": problemResponse(
        forbiddenProblem("Restores were refused.", "/api/v1/restores"),
      ),
    });
    mountApp("/restores");
    const region = await screen.findByRole("region", { name: "Restores" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("Restores were refused");
    expect(region.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(region).queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("renders the error state with a retry for any other failure", async () => {
    mockApi({
      "/api/v1/restores": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/restores");
    const region = await screen.findByRole("region", { name: "Restores" });
    expect(await within(region).findByRole("alert")).toHaveTextContent("answered 502");
    expect(within(region).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("shows a skeleton while the restores load", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/restores");
    const region = await screen.findByRole("region", { name: "Restores" });
    expect(within(region).getByRole("status", { busy: true })).toBeInTheDocument();
  });
});

describe("Restores — kind identity", () => {
  it("marks each restore and names its repository as a reference", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows) });
    mountApp("/restores");
    const row = nth(bodyRows(await table()), 0);
    expect(row).toHaveAttribute("data-kind", "restore");
    expect(row.querySelector(".has-stripe")).toBeNull();
    expect(row.querySelector('a.ref[data-kind="repository"]')?.getAttribute("href")).toMatch(
      /inspect=repository%2Fmedia%2Fnas$/,
    );
  });

  it("never says not started of a restore that ran: its start was not recorded", async () => {
    mockApi({ "/api/v1/restores": jsonResponse(rows) });
    mountApp("/restores");
    const table = await screen.findByRole("table", { name: "Restores" });
    const failed = nth(bodyRows(table), 1);
    expect(failed).toHaveTextContent("Failed");
    expect(failed).toHaveTextContent("start not recorded");
    expect(failed).not.toHaveTextContent("not started");
  });

  it("says not started of one still waiting, and keeps the server's newest-first order", async () => {
    const waiting: RestoreRow = { ...nth(rows, 1), name: "queued", phase: "pending" };
    // As the server sends them: newest first by creation, whatever their names
    // or start times would sort to.
    mockApi({ "/api/v1/restores": jsonResponse([waiting, nth(rows, 1), nth(rows, 0)]) });
    mountApp("/restores");
    const body = bodyRows(await screen.findByRole("table", { name: "Restores" }));
    expect(body.map((r) => within(r).getAllByRole("link")[0]?.textContent)).toEqual([
      "queued",
      "failed-one",
      "recover-db",
    ]);
    expect(nth(body, 0)).toHaveTextContent("not started");
  });
});
