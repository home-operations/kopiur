import { screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../api/problem";
import { setThemePreference } from "../util/theme";
import { alice, fetchMock, mockShell, mountAt } from "./AppShell.test-utils";
import { CAPABILITY_KEYS, capabilityReason } from "./capabilities";

beforeEach(() => {
  fetchMock.resetMocks();
  problemBanner.dismiss();
  setThemePreference("system");
});

afterEach(() => {
  setThemePreference("system");
});

describe("AppShell", () => {
  it("shows the signed-in identity and re-asks /me for the current namespace", async () => {
    mockShell();
    mountAt("/policies?namespace=prod");

    const summary = await screen.findByText("alice", { selector: ".identity__user" });
    expect(summary.closest(".identity")).toHaveTextContent("via proxy headers");
    const called = fetchMock.mock.calls.map(([input]) => {
      if (typeof input === "string") {
        return input;
      }
      return input instanceof URL ? input.href : input.url;
    });
    expect(called).toContain("/api/v1/me?namespace=prod");
  });

  it("keeps the groups allowedGroups dropped out of the identity, behind one collapsed line", async () => {
    mockShell({ ...alice, droppedGroups: ["Domain Users", "Qsync"] });
    mountAt("/maintenance");
    await screen.findByText("alice", { selector: ".identity__user" });
    // Not a row of the identity summary: what grants access is listed there,
    // and a dropped group grants nothing.
    const grid = document.querySelector<HTMLElement>(".identity__grid");
    if (grid === null) throw new Error("no identity grid");
    expect(grid).not.toHaveTextContent("Domain Users");
    expect(within(grid).queryByText("Not forwarded")).toBeNull();
    // The troubleshooting answer is still one click away, collapsed.
    const line = screen.getByText("2 groups not forwarded");
    const disclosure = line.closest("details");
    expect(disclosure).toHaveClass("identity__dropped");
    expect(disclosure).not.toHaveAttribute("open");
    expect(disclosure).toHaveTextContent("Domain Users, Qsync");
    expect(disclosure).toHaveTextContent("ui.auth.allowedGroups");
  });

  it("says one group in the singular", async () => {
    mockShell({ ...alice, droppedGroups: ["Qsync"] });
    mountAt("/maintenance");
    await screen.findByText("alice", { selector: ".identity__user" });
    expect(screen.getByText("1 group not forwarded")).toBeInTheDocument();
  });

  it("has no not-forwarded line when every asserted group was kept", async () => {
    mockShell();
    mountAt("/maintenance");
    await screen.findByText("alice", { selector: ".identity__user" });
    expect(screen.queryByText(/not forwarded/i)).toBeNull();
    expect(document.querySelector(".identity__dropped")).toBeNull();
  });

  it("lists every capability with a check or a cross and the word", async () => {
    mockShell();
    // A placeholder section: the overview at "/" and the topology both have
    // reads of their own now, and these tests are about the shell, not the
    // route inside it.
    mountAt("/maintenance");
    await screen.findByText("alice", { selector: ".identity__user" });
    const list = screen.getByRole("list", { name: "Capabilities" });
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(CAPABILITY_KEYS.length);
    expect(within(list).getByText("Delete snapshots").closest("li")).toHaveAttribute(
      "data-allowed",
      "false",
    );
    expect(within(list).getByText("Delete snapshots").closest("li")).toHaveTextContent(
      "not permitted",
    );
    expect(within(list).getByText("Snapshot now").closest("li")).toHaveAttribute(
      "data-allowed",
      "true",
    );
    expect(list.closest(".identity")).toHaveTextContent("7 of 13 actions permitted cluster-wide");
  });

  it("reports a failed /me to the global banner and says the identity is unavailable", async () => {
    fetchMock.mockResponse("<html>gateway</html>", {
      status: 502,
      headers: { "content-type": "text/html" },
    });
    // The one address with no read of its own. Every section is a real view
    // now, so any of them would answer this blanket 502 with an error state
    // of its own and put a second alert on the page — and this test is about
    // the shell's global banner, not about whichever route is under it.
    mountAt("/nowhere/at/all");
    await screen.findByText("identity unavailable");
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Identity (/api/v1/me)");
    expect(alert).toHaveTextContent("GET /api/v1/me answered 502");
    expect(alert).toHaveTextContent(/Fix/);
  });
});

describe("capabilityReason", () => {
  it("is undefined when allowed, and names the action, the user and the scope when not", () => {
    expect(capabilityReason(alice, "createSnapshots", "prod")).toBeUndefined();
    expect(capabilityReason(alice, "deleteSnapshots", "prod")).toContain(
      "Delete snapshots is not permitted for alice in namespace prod",
    );
    expect(capabilityReason(alice, "deleteSnapshots", undefined)).toContain("cluster-wide");
    expect(capabilityReason(alice, "deleteSnapshots", "prod")).toContain("kopiur-ui-editor");
  });

  it("requires every grant in a list — starting a browse session takes two", () => {
    expect(capabilityReason(alice, ["createSessionJobs", "execSessions"], "prod")).toContain(
      "Read through browse sessions is not permitted",
    );
    expect(
      capabilityReason(
        { ...alice, can: { ...alice.can, execSessions: true } },
        ["createSessionJobs", "execSessions"],
        "prod",
      ),
    ).toBeUndefined();
  });

  it("explains that permissions are still loading rather than pretending they are denied", () => {
    expect(capabilityReason(undefined, "createSnapshots", "prod")).toMatch(/not loaded/);
  });
});
