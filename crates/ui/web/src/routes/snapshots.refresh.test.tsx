import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Page, SnapshotRow } from "../api/types";
import { bodyRows, jsonResponse, mockApi, mountApp, nth, problemResponse } from "../test-utils";
import { refreshProblem } from "../testing/overviewFixtures";

afterEach(() => {
  vi.useRealTimers();
});

function row(name: string, over: Partial<SnapshotRow> = {}): SnapshotRow {
  return {
    namespace: "media",
    name,
    phase: "succeeded",
    origin: "scheduled",
    policy: "nightly",
    repository: "Repository/media/nas",
    startTime: "2026-09-09T01:00:00Z",
    endTime: "2026-09-09T01:04:00Z",
    pinned: false,
    ...over,
  };
}

function page(items: SnapshotRow[], over: Partial<Page<SnapshotRow>> = {}): Page<SnapshotRow> {
  return { items, total: items.length, offset: 0, limit: 50, ...over };
}

const list = () => screen.findByRole("table", { name: "Snapshots" });

/** A response the test lets go of when it chooses, to look at what is drawn meanwhile. */
function held() {
  let release: (response: Response) => void = () => undefined;
  const pending = new Promise<Response>((resolve) => {
    release = resolve;
  });
  return { pending: pending as unknown as Response, release };
}

describe("Snapshots — a refresh that fails", () => {
  async function loadThenFail(status: number) {
    let failing = false;
    mockApi({
      "/api/v1/snapshots": () =>
        failing ? problemResponse(refreshProblem(status)) : jsonResponse(page([row("nightly-29")])),
    });
    const { client } = mountApp("/snapshots?namespace=media");
    await list();
    failing = true;
    await act(() => client.refetchQueries({ queryKey: ["snapshots"] }));
  }

  it("keeps the rows through a 503, and says the data is old", async () => {
    await loadThenFail(503);
    expect(await screen.findByText(/Could not refresh; showing data from/)).toHaveTextContent(
      "The apiserver did not answer.",
    );
    expect(bodyRows(await list())).toHaveLength(1);
    expect(screen.queryByText(/Could not load/)).toBeNull();
  });

  it("removes the rows when the refresh is refused", async () => {
    await loadThenFail(403);
    await waitFor(() => {
      expect(document.querySelector('[data-state="not-permitted"]')).not.toBeNull();
    });
    expect(screen.queryByRole("table", { name: "Snapshots" })).toBeNull();
    expect(screen.queryByText(/Could not refresh/)).toBeNull();
  });
});

describe("Snapshots — paging, sorting and filtering in place", () => {
  it("keeps the page on screen, and focus on the step, while the next one loads", async () => {
    const next = held();
    mockApi({
      "/api/v1/snapshots": (url) =>
        url.searchParams.has("offset")
          ? next.pending
          : jsonResponse(page([row("nightly-29")], { total: 60 })),
    });
    mountApp("/snapshots?namespace=media");
    const table = await list();
    const user = userEvent.setup();
    const step = screen.getByRole("link", { name: "Next" });
    await user.click(step);
    // The old page is still there, marked as on its way out, and the reader's
    // place on the page — the link they just used — is not taken from them.
    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Snapshots" })).toHaveAttribute(
        "aria-busy",
        "true",
      );
    });
    expect(screen.getByRole("table", { name: "Snapshots" })).toBe(table);
    expect(within(table).getByRole("link", { name: "nightly-29" })).toBeInTheDocument();
    expect(screen.queryByText("Loading snapshots…")).toBeNull();
    expect(screen.getByRole("link", { name: "Next" })).toBe(step);
    expect(step).toHaveFocus();
    await act(async () => {
      next.release(jsonResponse(page([row("nightly-01")], { total: 60, offset: 50 })));
      await Promise.resolve();
    });
    expect(await screen.findByRole("link", { name: "nightly-01" })).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "nightly-29" })).toBeNull();
    expect(screen.getByRole("region", { name: "Snapshots" })).not.toHaveAttribute("aria-busy");
  });

  it("keeps the rows while a new sort is on its way", async () => {
    const sorted = held();
    mockApi({
      "/api/v1/snapshots": (url) =>
        url.searchParams.has("sort") ? sorted.pending : jsonResponse(page([row("nightly-29")])),
    });
    mountApp("/snapshots?namespace=media");
    const table = await list();
    await userEvent.setup().click(within(table).getByRole("button", { name: /Size/ }));
    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Snapshots" })).toHaveAttribute(
        "aria-busy",
        "true",
      );
    });
    expect(screen.getByRole("table", { name: "Snapshots" })).toBe(table);
    expect(screen.queryByText("Loading snapshots…")).toBeNull();
  });

  it("never shows one namespace's rows under another's name", async () => {
    const billing = held();
    mockApi({
      "/api/v1/snapshots": (url) =>
        url.searchParams.get("namespace") === "billing"
          ? billing.pending
          : jsonResponse(page([row("nightly-29")])),
    });
    const { router } = mountApp("/snapshots?namespace=media");
    await list();
    await act(() => router.navigate({ to: "/snapshots", search: { namespace: "billing" } }));
    await waitFor(() => {
      expect(screen.getByText("Loading snapshots…")).toBeInTheDocument();
    });
    expect(screen.queryByRole("link", { name: "nightly-29" })).toBeNull();
  });
});

describe("Snapshots — the filters", () => {
  it("Clear all drops the filters and keeps the order a person chose", async () => {
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row("nightly-29")])) });
    const { router } = mountApp("/snapshots?namespace=media&phase=failed&sort=-size");
    await list();
    await userEvent.setup().click(screen.getByRole("link", { name: "Clear all" }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ namespace: "media", sort: "-size" });
    });
  });
});

describe("Snapshots — the table's clock", () => {
  it("ages its rows as time passes, without asking the server again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date("2026-09-09T01:00:30Z") });
    mockApi({ "/api/v1/snapshots": jsonResponse(page([row("nightly-29")])) });
    mountApp("/snapshots?namespace=media");
    const started = () =>
      within(nth(bodyRows(screen.getByRole("table", { name: "Snapshots" })), 0)).getByText(
        /^\d+s ago$/,
        { selector: "time" },
      );
    await list();
    expect(started()).toHaveTextContent("30s");
    await act(() => vi.advanceTimersByTimeAsync(12_000));
    expect(started().textContent).toMatch(/^4[0-5]s ago$/);
  });
});
