import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import {
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  mockApi,
  mountApp,
  problemResponse,
} from "../../../test-utils";
import { detail, drawer, foot, OPEN, openTab, PATH, row } from "./SnapshotDrawer.test-utils";

describe("Snapshot drawer", () => {
  it("leads with a verdict naming the phase and the policy, and tabs the rest", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const verdict = await screen.findByRole("status", { name: "Snapshot verdict" });
    expect(verdict).toHaveTextContent("Succeeded");
    expect(verdict).toHaveTextContent("nightly");
    expect(calledPaths()).toContain(PATH);
    expect(
      within(await drawer())
        .getAllByRole("tab")
        .map((t) => t.textContent),
    ).toEqual(["Overview", "Retention", "Log", "Details"]);
  });

  it("chains the repository and the policy it was made through", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ repository: "Repository/media/nas" }) })) });
    mountApp(OPEN);
    const chain = await within(await drawer()).findByRole("list", { name: "Where this sits" });
    expect(
      within(chain)
        .getByRole("link", { name: /SnapshotPolicy.*nightly/ })
        .getAttribute("href"),
    ).toMatch(/inspect=[^&]+%2Csnapshot-policy%2Fmedia%2Fnightly$/);
    expect(within(chain).getByRole("link", { name: /Repository.*nas/ })).toBeInTheDocument();
    expect(chain).not.toHaveTextContent("this snapshot");
  });

  it("renders new bytes as not reported, never as a blank or a zero", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    const run = within(await openTab("Overview")).getByRole("region", { name: "This run" });
    expect(run).toHaveTextContent("New bytes");
    expect(run).toHaveTextContent("not reported");
    expect(run).not.toHaveTextContent("New bytes0 B");
  });

  it("keeps the name kopia recorded, only where it is not the policy's own", async () => {
    const recordedIdentity = "kopiur@home:/media/nightly/data";
    for (const over of [{ recordedIdentity }, {}]) {
      mockApi({ [PATH]: jsonResponse(detail({ row: row(over) })) });
      mountApp(OPEN);
      const storage = within(await openTab("Overview")).getByRole("region", {
        name: "In the repository",
      });
      expect(storage).toHaveTextContent("kopia identitykopiur@media:/data");
      const recorded = within(storage).queryByText("Recorded as");
      if ("recordedIdentity" in over) {
        expect(recorded?.nextSibling).toHaveTextContent(recordedIdentity);
      } else {
        expect(recorded).toBeNull();
      }
      cleanup();
    }
  });

  it("never renders an absent deletion policy as a default", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ deletionPolicy: null }) })) });
    mountApp(OPEN);
    const storage = within(await openTab("Overview")).getByRole("region", {
      name: "In the repository",
    });
    expect(storage).toHaveTextContent("not set (the operator decides)");
    expect(storage).not.toHaveTextContent("Deletion policyDelete");
  });

  it("charts this snapshot's size among its policy's runs into the same repository, only once its section is opened", async () => {
    mockApi({
      [PATH]: jsonResponse(detail({ row: row({ repository: "Repository/media/nas" }) })),
      "/api/v1/snapshots": jsonResponse({
        items: [
          row({ name: "nightly-30", endTime: "2026-09-10T01:04:00Z", sizeBytes: 1_100_000_000 }),
          row({ repository: "Repository/media/nas" }),
          row({ name: "nightly-28", endTime: "2026-09-08T01:04:00Z", sizeBytes: 900_000_000 }),
        ],
        total: 3,
        offset: 0,
        limit: 100,
      }),
    });
    mountApp(OPEN);
    await drawer();
    const storage = await openTab("Overview");
    const section = within(storage).getByRole("region", { name: "Size over time" });
    // Not read until the section is opened: a policy's history is a list call.
    expect(calledPaths().filter((p) => p.startsWith("/api/v1/snapshots?"))).toHaveLength(0);
    await userEvent.click(within(section).getByRole("button", { name: "Size over time" }));
    const figure = await within(section).findByRole("figure");
    // Its own point is the one the readout shows, not the newest run's.
    expect(within(figure).getByRole("status")).toHaveTextContent("nightly-29");
    expect(within(figure).getByRole("status")).toHaveTextContent("(this snapshot)");
    const asked = calledPaths().find((p) => p.startsWith("/api/v1/snapshots?")) ?? "";
    expect(section).toHaveTextContent("All 3 snapshots of nightly");
    // What is shown is the chart's to say, never a blanket claim above it.
    expect(section).not.toHaveTextContent("point is the one shown");
    expect(asked).toContain("namespace=media");
    expect(asked).toContain("policy=nightly");
    expect(asked).toContain(`repository=${encodeURIComponent("Repository/media/nas")}`);
  });

  it("says there is no history to chart for a snapshot no policy governs", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ policy: null }) })) });
    mountApp(OPEN);
    const storage = await openTab("Overview");
    const section = within(storage).getByRole("region", { name: "Size over time" });
    await userEvent.click(within(section).getByRole("button", { name: "Size over time" }));
    expect(section).toHaveTextContent("no runs to trend against");
    expect(calledPaths().filter((p) => p.startsWith("/api/v1/snapshots?"))).toHaveLength(0);
  });

  it("opens Browse from the action bar with this snapshot chosen, keeping the console's scope", async () => {
    mockApi({
      [PATH]: jsonResponse(detail()),
      // No session yet — the browse page's ordinary first state.
      [`${PATH}/session`]: problemResponse({
        type: "urn:kopiur:problem:session-required",
        title: "Session required",
        status: 404,
        detail: "No browse session is running for media/nightly-29.",
        what: "No browse session is running for media/nightly-29.",
        why: "Listing a snapshot needs a mover pod holding the repository open.",
        fix: "start a browse session",
        instance: `${PATH}/session`,
        kubeReason: null,
      }),
    });
    const { router } = mountApp(`/doctor?namespace=media&inspect=snapshot/media/nightly-29`);
    const link = await within(await foot()).findByRole("link", { name: /Browse files/ });
    expect(link).toHaveAttribute("href", "/browse?namespace=media&snapshot=media%2Fnightly-29");
    await userEvent.click(link);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/browse");
    });
    expect(await screen.findByText("No browse session is running")).toBeInTheDocument();
    expect(router.state.location.search).toEqual({
      namespace: "media",
      snapshot: "media/nightly-29",
    });
  });

  it("offers no browse link when the operator says it cannot be browsed, and says why", async () => {
    mockApi({
      [PATH]: jsonResponse(
        detail({
          browsable: false,
          browseBlocker: "This backup failed, so it wrote no snapshot to browse.",
        }),
      ),
    });
    mountApp(OPEN);
    const storage = await openTab("Overview");
    expect(within(storage).getByText(/wrote no snapshot to browse/)).toBeInTheDocument();
    expect(within(await foot()).queryByRole("link", { name: /Browse files/ })).toBeNull();
  });

  it("puts the failure at the top, with the operator's retry advice on the fix plate", async () => {
    mockApi({
      [PATH]: jsonResponse(
        detail({
          row: row({ phase: "failed" }),
          failure: {
            kopiaErrorClass: "RepositoryUnreachable",
            message: "dial tcp: i/o timeout",
            exitCode: 1,
            retryRecommended: true,
            op: "snapshot",
          },
        }),
      ),
    });
    mountApp(OPEN);
    const finding = await within(await drawer()).findByRole("article", {
      name: "RepositoryUnreachable",
    });
    expect(finding).toHaveTextContent("dial tcp: i/o timeout");
    expect(finding.querySelector(".finding__why")).toHaveTextContent(
      "The snapshot step of the mover Job is what failed.",
    );
    expect(finding.querySelector(".fix-plate")).toHaveTextContent("take the snapshot again");
    expect(finding).toHaveTextContent("mover exit code 1");
    expect(within(await drawer()).getByRole("region", { name: "Why it failed" })).toContainElement(
      finding,
    );
  });

  it("shows the redacted log tail the server sent, verbatim, in a tab of its own", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ logTail: ["uploading /data", "done"] })) });
    mountApp(OPEN);
    expect(
      within(await openTab("Log")).getByLabelText("Last lines of the mover log"),
    ).toHaveTextContent("uploading /data");
  });

  it("keeps the Log tab when the mover wrote nothing, and says so", async () => {
    mockApi({ [PATH]: jsonResponse(detail({ logTail: [] })) });
    mountApp(OPEN);
    const log = await openTab("Log");
    expect(within(log).getByText(/wrote no log lines/)).toBeInTheDocument();
    expect(within(log).queryByLabelText("Last lines of the mover log")).toBeNull();
  });

  it("says the operator wrote no conditions rather than implying health", async () => {
    mockApi({ [PATH]: jsonResponse(detail()) });
    mountApp(OPEN);
    expect(
      within(await openTab("Details")).getByText(
        /No conditions yet: the operator has not reconciled/,
      ),
    ).toBeInTheDocument();
  });

  it("says a snapshot the server no longer has may have been deleted", async () => {
    mockApi({
      [PATH]: problemResponse({
        type: "urn:kopiur:problem:not-found",
        title: "Not Found",
        status: 404,
        detail: "gone",
        what: "There is no Snapshot called nightly-29 in namespace media.",
        why: "It was pruned by retention, deleted, or never existed.",
        fix: "reload the snapshots list to see what the cluster holds now",
        instance: PATH,
      }),
    });
    mountApp(OPEN);
    expect(
      await within(await drawer()).findByText(/No Snapshot named nightly-29 in media/),
    ).toBeInTheDocument();
  });

  it("renders a 403 as not permitted rather than as a missing snapshot", async () => {
    mockApi({
      [PATH]: problemResponse(forbiddenProblem("read this snapshot", PATH)),
    });
    mountApp(OPEN);
    expect(
      await within(await drawer()).findByText(/Not permitted to view Snapshot nightly-29/),
    ).toBeInTheDocument();
  });

  it("announces the skeleton while the snapshot is in flight", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp(OPEN);
    expect(await within(await drawer()).findByRole("status", { busy: true })).toBeInTheDocument();
  });

  it("renders a phase this build does not know without crashing", async () => {
    mockApi({
      [PATH]: jsonResponse(detail({ row: row({ phase: { unknown: { raw: "Weird" } } }) })),
    });
    mountApp(OPEN);
    const verdict = await screen.findByRole("status", { name: "Snapshot verdict" });
    expect(verdict).toHaveTextContent("Weird");
    expect(document.querySelector(".side-panel__status .health")).toHaveAttribute(
      "data-health",
      "unknown",
    );
  });

  it("says Took is not available when the end precedes the start (clock skew)", async () => {
    // The fixture starts at 01:00:00; an end a minute earlier is clock skew.
    mockApi({ [PATH]: jsonResponse(detail({ row: row({ endTime: "2026-09-09T00:59:00Z" }) })) });
    mountApp(OPEN);
    await screen.findByRole("status", { name: "Snapshot verdict" });
    const took = [...(await drawer()).querySelectorAll<HTMLElement>(".stats__item")].find((item) =>
      item.textContent.startsWith("Took"),
    );
    expect(took?.querySelector(".absent")).toHaveTextContent("—");
    expect(took).not.toHaveTextContent("Took-");
  });
});
