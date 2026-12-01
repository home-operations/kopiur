import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import {
  bodyRows,
  calledPaths,
  jsonResponse,
  mockApi,
  mountApp,
  nth,
  problemResponse,
} from "../../../test-utils";
import {
  candidate,
  detail,
  OPEN,
  openTab,
  PATH,
  plan,
  RETENTION,
  row,
} from "./SnapshotDrawer.test-utils";

describe("Snapshot drawer", () => {
  it("shows the cheap retention verdict without fetching the plan", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    await screen.findByRole("status", { name: "Snapshot verdict" });
    // Not until the Retention tab is opened.
    expect(calledPaths()).not.toContain(RETENTION);
    mockApi({ [PATH]: jsonResponse(detail()), [RETENTION]: jsonResponse(plan()) });
    const tab = await openTab("Retention");
    expect(within(tab).getByText(/Today's retention keeps this snapshot/)).toHaveTextContent(
      "keepDaily slot 1",
    );
  });

  it("reads the bucketed plan when its tab is opened, and only then", async () => {
    mockApi({ [PATH]: jsonResponse(detail()), [RETENTION]: jsonResponse(plan()) });
    mountApp(OPEN);
    await screen.findByRole("status", { name: "Snapshot verdict" });
    expect(calledPaths()).not.toContain(RETENTION);
    const tab = await openTab("Retention");
    const table = await within(tab).findByRole("table", { name: /Candidates in/ });
    const rows = bodyRows(table);
    expect(rows).toHaveLength(2);
    expect(nth(rows, 0)).toHaveAttribute("data-subject", "true");
    expect(within(nth(rows, 1)).getByText("Pruned")).toBeInTheDocument();
    expect(calledPaths()).toContain(RETENTION);
  });

  it("renders an unbounded plan as no retention configured, never as a prune", async () => {
    mockApi({
      [PATH]: jsonResponse(detail({ retentionPreview: null })),
      [RETENTION]: jsonResponse(
        plan({
          unbounded: true,
          buckets: [{ key: "", candidates: [candidate({ kept: true, rules: [], subject: true })] }],
        }),
      ),
    });
    mountApp(OPEN);
    const tab = await openTab("Retention");
    expect(await within(tab).findByText(/No GFS retention is configured/)).toBeInTheDocument();
    const rows = bodyRows(within(tab).getByRole("table", { name: /Candidates in/ }));
    expect(nth(rows, 0)).not.toHaveTextContent(/prun/i);
  });

  it("renders the plan's 422 explanations as findings, not as a broken panel", async () => {
    mockApi({
      [PATH]: jsonResponse(detail({ retentionPreview: null, row: row({ policy: null }) })),
      [RETENTION]: problemResponse({
        type: "urn:kopiur:problem:no-retention-policy",
        title: "Unprocessable Entity",
        status: 422,
        detail: "not governed",
        what: "Snapshot media/nightly-29 is not governed by a SnapshotPolicy.",
        why: "GFS retention is configured on a SnapshotPolicy, and this snapshot names none.",
        fix: "look at the repository's catalog settings instead",
        instance: RETENTION,
      }),
    });
    mountApp(OPEN);
    const tab = await openTab("Retention");
    // The server's own sentence, not a paraphrase.
    expect(
      await within(tab).findByText(
        "Snapshot media/nightly-29 is not governed by a SnapshotPolicy.",
      ),
    ).toBeInTheDocument();
    expect(
      within(tab).getAllByText(/look at the repository's catalog settings/).length,
    ).toBeGreaterThan(0);
    expect(within(tab).queryByText(/Could not load the retention plan/)).not.toBeInTheDocument();
  });

  it("says why there is no verdict, without claiming it could not be worked out", async () => {
    mockApi({
      [PATH]: jsonResponse(
        detail({ retentionPreview: null, row: row({ phase: "failed", policy: null }) }),
      ),
    });
    mountApp(OPEN);
    expect(
      within(await openTab("Retention")).getByText(/because no SnapshotPolicy governs it/),
    ).toBeInTheDocument();
  });
});
