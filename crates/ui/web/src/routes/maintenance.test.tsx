import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";

import type { ActionReceipt, MaintenanceRow, MaintenanceRunBody } from "../api/types";
import { forgetColumnPrefs } from "../components/columnPrefs";
import {
  calledPaths,
  fetchMock,
  forbiddenProblem,
  jsonResponse,
  meWith,
  mockApi,
  mountApp,
  nth,
  notifications,
  pickOption,
  problemResponse,
  sentBody,
  unletteredLamps,
} from "../test-utils";

const RUN = "/api/v1/actions/maintenance-run";

const rows: MaintenanceRow[] = [
  {
    readinessMode: "reconciled",
    namespace: "media",
    name: "nas-maintenance",
    repository: "Repository/media/nas",
    owner: "Repository/nas",
    managedByRepository: true,
    quick: {
      lastRunAt: "2026-09-10T09:00:00Z",
      nextScheduledAt: null,
      consecutiveFailures: 0,
      lastContentReclaimedBytes: null,
    },
    full: {
      lastRunAt: null,
      nextScheduledAt: null,
      consecutiveFailures: 2,
      lastContentReclaimedBytes: 4096,
    },
    manualRun: null,
  },
  {
    readinessMode: "reconciled",
    // A ClusterRepository's Maintenance lives in the operator's namespace,
    // not the repository's — which is the namespace the grant is judged in.
    namespace: "kopiur-system",
    name: "shared-maintenance",
    repository: "ClusterRepository/shared",
    owner: null,
    managedByRepository: false,
    quick: {
      lastRunAt: null,
      nextScheduledAt: null,
      consecutiveFailures: 0,
      lastContentReclaimedBytes: null,
    },
    full: {
      lastRunAt: null,
      nextScheduledAt: null,
      consecutiveFailures: 0,
      lastContentReclaimedBytes: null,
    },
    manualRun: {
      requestedAt: "2026-09-10T06:00:00Z",
      mode: "full",
      phase: "Running",
      completedAt: null,
    },
  },
];

const receipt: ActionReceipt = {
  kind: "Maintenance",
  created: [],
  requestedAt: "2026-09-10T10:00:00Z",
  note: null,
};

function region(name: string) {
  return screen.findByRole("region", { name });
}

function table() {
  return screen.findByRole("table", { name: "Maintenance" });
}

/** The ledger row a Maintenance is on, found by its name link. */
async function row(name: string): Promise<HTMLElement> {
  const link = within(await table()).getByRole("link", { name });
  const tr = link.closest("tr");
  if (tr === null) throw new Error(`no row for ${name}`);
  return tr;
}

const headers = async () =>
  within(await table())
    .getAllByRole("columnheader")
    .map((th) => th.textContent);

afterEach(() => {
  window.localStorage.clear();
  forgetColumnPrefs();
});

describe("Maintenance", () => {
  it("lists each Maintenance as a row of the ledger, with the repository it governs", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const first = await row("nas-maintenance");
    expect(first.querySelector('a.ref[data-kind="repository"]')).toHaveTextContent("nas");
    expect(first).toHaveTextContent("media");
    const second = await row("shared-maintenance");
    expect(
      second.querySelector('a.ref[data-kind="cluster-repository"]')?.getAttribute("href"),
    ).toMatch(/inspect=cluster-repository%2Fshared$/);
    // One ledger, not a card per object.
    expect(document.querySelector(".maintenance-card")).toBeNull();
  });

  it("opens a Maintenance object in the resource drawer from its row", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    await userEvent.click(await screen.findByRole("link", { name: "nas-maintenance" }));
    const dialog = await screen.findByRole("dialog", { name: /nas-maintenance/ });
    expect(dialog).toHaveAttribute("data-kind", "maintenance");
  });

  it("says in a word whether editing this object will stick, with the consequence on hover", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const managed = within(await row("nas-maintenance")).getByText("managed");
    expect(managed).toHaveAttribute("title", expect.stringContaining("reconciled away"));
    const authored = within(await row("shared-maintenance")).getByText("user-authored");
    expect(authored).toHaveAttribute("title", expect.stringContaining("never rewrites it"));
    // One word, not a sentence under every name.
    expect(await row("nas-maintenance")).not.toHaveTextContent("reconciled away");
  });

  it("never says no run has completed beside a run time: the verdict is what is missing", async () => {
    // The mover stamps lastRunAt when a run starts; the operator records the
    // verdict when its Job finishes. Between the two there is a time and no
    // verdict — and both are true.
    const started = { ...nth(rows, 0), name: "running", lastRunSucceeded: null };
    const idle = {
      ...nth(rows, 1),
      name: "idle",
      manualRun: null,
      lastRunSucceeded: null,
    };
    mockApi({ "/api/v1/maintenance": jsonResponse([started, idle]) });
    mountApp("/maintenance");
    const running = await row("running");
    expect(running).not.toHaveTextContent("no completed run yet");
    expect(within(running).getByText("no verdict yet")).toHaveAttribute(
      "title",
      expect.stringContaining("written when a run starts"),
    );
    // With no run time on either track, "no completed run yet" is the truth.
    expect(await row("idle")).toHaveTextContent("no completed run yet");
  });

  it("renders both tracks, a track that has never run, and a failure count", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const first = await row("nas-maintenance");
    expect(await headers()).toEqual(
      expect.arrayContaining(["Quick last run", "Full last run", "Reclaimed"]),
    );
    // A failure count is `0` on every healthy row: its columns are off until
    // asked for, and the count rides beside the last run when there is one.
    expect(await headers()).not.toContain("Full failures");
    expect(within(first).getByText("never run")).toBeInTheDocument();
    expect(first).toHaveTextContent("4.0 KiB");
  });

  it("lamps a track that has never run, and the count of failures behind it", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const first = await row("nas-maintenance");

    // "never run" keeps its own wording and gains the icon.
    const never = within(first).getByText("never run").closest(".health");
    expect(never).toHaveAttribute("data-health", "failed");
    expect(never?.querySelector("svg")).not.toBeNull();

    // The failure count is the one value that could not speak for itself: a
    // red "2" beside a plain "0" differed by hue and nothing else, and with
    // the icon aria-hidden a screen reader heard only the digit. Here the
    // lamp's word IS spoken, because the operator did publish the failures.
    const failures = within(first).getByText("2 failed").closest(".health");
    expect(failures).toHaveAttribute("data-health", "failed");
    expect(failures?.querySelector("svg")).not.toBeNull();
    expect(failures).toHaveTextContent("2 failed (Failed)");

    // A track with no failures says nothing: no lamp, and no bare 0.
    expect(within(first).getAllByText(/failed/)).toHaveLength(1);

    // The counts are still columns for whoever wants them.
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: /^Columns/ }));
    await user.click(screen.getByRole("checkbox", { name: "Quick failures" }));
    await user.click(screen.getByRole("checkbox", { name: "Full failures" }));
    const again = await row("nas-maintenance");
    expect(within(again).getByText("2").closest(".health")).toHaveTextContent("2 (Failed)");
    // A measured zero stays quiet: an amber board hides the row that matters.
    expect(within(again).getByText("0").closest(".health")).toBeNull();
  });

  it("leaves no health colour on this screen carried by hue alone", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    await row("nas-maintenance");
    expect(unletteredLamps(document.body)).toEqual([]);
  });

  it("keeps the next-run columns, which nothing writes yet, off until asked for", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const first = await row("nas-maintenance");
    expect(await headers()).not.toContain("Quick next run");
    expect(within(first).queryByText("not reported")).toBeNull();

    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: /^Columns/ }));
    await user.click(screen.getByRole("checkbox", { name: "Quick next run" }));
    await user.click(screen.getByRole("checkbox", { name: "Full next run" }));
    const again = await row("nas-maintenance");
    expect(within(again).getAllByText("not reported")).toHaveLength(2);
    expect(within(again).getAllByTitle(/No controller writes/)[0]).toBeDefined();
  });

  it("shows a pending manual run with the token the operator echoes back", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const second = await row("shared-maintenance");
    expect(await headers()).toContain("Manual run");
    expect(second).toHaveTextContent("full");
    expect(second).toHaveTextContent("Running");
    expect(second).toHaveTextContent("asked for");
    expect(within(second).getByText("full").parentElement).toHaveAttribute(
      "title",
      "When the manual run was asked for",
    );
  });

  it("asks for a run on the Maintenance resource, with the mode chosen", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows), [RUN]: jsonResponse(receipt) });
    mountApp("/maintenance");
    const user = userEvent.setup();
    const trigger = await screen.findByRole("button", {
      name: "Run maintenance for Repository/media/nas",
    });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    await pickOption(user, "Mode", "full");
    await user.click(screen.getByRole("button", { name: "Request the run" }));
    const expected: MaintenanceRunBody = {
      namespace: "media",
      name: "nas-maintenance",
      mode: "full",
    };
    expect(sentBody(RUN)).toEqual(expected);
    // The answer is a toast, not squeezed into the row.
    const answer = await within(await notifications()).findByRole("status");
    expect(answer).toHaveTextContent("Run full maintenance on media/nas-maintenance requested");
    expect(answer.closest("table")).toBeNull();
  });

  it("asks in a popover anchored to its button, one at a time, and Escape hands focus back", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows), [RUN]: jsonResponse(receipt) });
    mountApp("/maintenance");
    const user = userEvent.setup();
    const name = "Run maintenance for Repository/media/nas";
    const trigger = await screen.findByRole("button", { name });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    await user.click(trigger);
    const popover = screen.getByRole("dialog", { name });
    expect(popover).toHaveClass("popover__panel");
    expect(popover.closest(".popover")).toContainElement(trigger);
    // A table cell's button says "Run"; its name says which repository. The
    // card clips, so the question is pinned to the button on screen.
    expect(trigger).toHaveTextContent(/^Run$/);
    expect(popover).toHaveAttribute("data-strategy", "fixed");
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(within(popover).getByLabelText("Mode")).toHaveFocus();

    // Opening the other card's run closes this one.
    const other = screen.getByRole("button", {
      name: /Run maintenance for ClusterRepository/,
    });
    await waitFor(() => {
      expect(other).not.toHaveAttribute("aria-disabled");
    });
    await user.click(other);
    expect(screen.queryByRole("dialog", { name })).toBeNull();
    expect(screen.getAllByRole("dialog")).toHaveLength(1);

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(other).toHaveFocus();
  });

  it("judges each run in the Maintenance's own namespace, not the repository's", async () => {
    mockApi({
      "/api/v1/maintenance": jsonResponse(rows),
      "/api/v1/me": (url) =>
        url.searchParams.get("namespace") === "media"
          ? meWith({ patchMaintenances: true })
          : meWith({}),
    });
    mountApp("/maintenance");
    const allowed = await screen.findByRole("button", {
      name: "Run maintenance for Repository/media/nas",
    });
    const refused = screen.getByRole("button", {
      name: "Run maintenance for ClusterRepository/shared",
    });
    await waitFor(() => {
      expect(refused).toHaveAttribute("aria-disabled", "true");
    });
    expect(allowed).not.toHaveAttribute("aria-disabled");
    expect(refused).toHaveAttribute(
      "data-reason",
      expect.stringContaining("in namespace kopiur-system"),
    );
    expect(calledPaths()).toContain("/api/v1/me?namespace=media");
    expect(calledPaths()).toContain("/api/v1/me?namespace=kopiur-system");
  });

  it("says an empty page is a risk rather than a quiet state", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse([]) });
    mountApp("/maintenance?namespace=prod");
    const empty = await screen.findByText("No maintenance in prod");
    expect(empty.closest('[role="status"]')).toHaveTextContent("growing without bound");
  });

  it("renders the not-permitted state for a 403 and offers no retry", async () => {
    mockApi({
      "/api/v1/maintenance": problemResponse(
        forbiddenProblem("Maintenance was refused.", "/api/v1/maintenance"),
      ),
    });
    mountApp("/maintenance");
    const section = await region("Maintenance");
    expect(await within(section).findByRole("alert")).toHaveTextContent("Maintenance was refused");
    expect(section.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    expect(within(section).queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("renders the error state with a retry for any other failure", async () => {
    mockApi({
      "/api/v1/maintenance": new Response("<html>gateway</html>", {
        status: 502,
        headers: { "content-type": "text/html" },
      }),
    });
    mountApp("/maintenance");
    const section = await region("Maintenance");
    expect(await within(section).findByRole("alert")).toHaveTextContent("answered 502");
    expect(within(section).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("shows a skeleton while maintenance loads", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse(() => new Promise<Response>(() => undefined));
    mountApp("/maintenance");
    const section = await region("Maintenance");
    expect(within(section).getByRole("status", { busy: true })).toBeInTheDocument();
  });
});

describe("Maintenance — kind identity", () => {
  it("marks each Maintenance with its kind and names its repository as a reference", async () => {
    mockApi({ "/api/v1/maintenance": jsonResponse(rows) });
    mountApp("/maintenance");
    const first = await row("nas-maintenance");
    expect(first).toHaveAttribute("data-kind", "maintenance");
    expect(first.querySelector(".has-stripe")).toBeNull();
    expect(first.querySelector('a.ref[data-kind="repository"]')?.getAttribute("href")).toMatch(
      /inspect=repository%2Fmedia%2Fnas$/,
    );
  });
});
