import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { PolicyDetail } from "../../api/types";
import { calledPaths, jsonResponse, mockApi, mountApp } from "../../test-utils";

const DETAIL = "/api/v1/policies/kopiur-dev/app-data";

function policy(activeSnapshotCount: number, lastSuccessfulSnapshot: string): PolicyDetail {
  return {
    row: {
      readinessMode: "reconciled",
      namespace: "kopiur-dev",
      name: "app-data",
      repositories: ["Repository/kopiur-dev/dev-repo"],
      missingRepositories: [],
      notVisibleRepositories: [],
      health: "healthy",
      multiRepo: false,
      suspended: false,
      lastSuccessfulSnapshot,
      lastVerified: null,
      activeSnapshotCount,
    },
    sources: [],
    verification: [],
    schedules: [],
    recentSnapshots: [],
    gates: [],
    conditions: [],
  };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("ResourceDrawer — while it is being kept live", () => {
  it("keeps an open, half-answered form through clock ticks and polls that change the data", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let count = 4;
    mockApi({
      "/api/v1/policies": () => jsonResponse([policy(count, "2026-10-08T02:20:00Z").row]),
      [DETAIL]: () => jsonResponse(policy(count, `2026-10-08T02:2${String(count)}:00Z`)),
    });
    mountApp("/policies?inspect=snapshot-policy/kopiur-dev/app-data");
    const dialog = await screen.findByRole("dialog", { name: /app-data/ });
    const trigger = await within(dialog).findByRole("button", { name: "Snapshot now" });
    await waitFor(() => {
      expect(trigger).not.toHaveAttribute("aria-disabled");
    });
    fireEvent.click(trigger);
    const pin = await within(dialog).findByRole("radio", { name: /Pin it/ });
    fireEvent.click(pin);
    const name = within(dialog).getByLabelText("Name (optional)");
    fireEvent.change(name, { target: { value: "before-upgrade" } });
    name.focus();

    const readsBefore = calledPaths().filter((p) => p === DETAIL).length;
    // Two polls' worth, each bringing a different answer, and a dozen ticks.
    count = 5;
    await act(() => vi.advanceTimersByTimeAsync(21_000));
    count = 6;
    await act(() => vi.advanceTimersByTimeAsync(21_000));
    expect(calledPaths().filter((p) => p === DETAIL).length).toBeGreaterThanOrEqual(
      readsBefore + 2,
    );

    // The same controls, still holding what was put in them, focus where it was.
    expect(within(dialog).getByRole("radio", { name: /Pin it/ })).toBe(pin);
    expect(pin).toBeChecked();
    expect(within(dialog).getByLabelText("Name (optional)")).toBe(name);
    expect(name).toHaveValue("before-upgrade");
    expect(name).toHaveFocus();
    expect(within(dialog).getByRole("button", { name: "Take the snapshot" })).not.toHaveAttribute(
      "aria-disabled",
    );
  });
});
