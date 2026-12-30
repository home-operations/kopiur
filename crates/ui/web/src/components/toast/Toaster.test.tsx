import { act, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ActionReceipt, Problem } from "../../api/types";
import { renderWithRouter } from "../../test-utils";
import { formatTimestamp } from "../../util/format";
import { Toaster } from "./Toaster";
import { readStyles } from "../../testing/css";
import { EXIT_MS } from "./durations";
import { toastHost } from "./toastHost";
import { RECEIPT_MS, RECEIPT_WITH_NOTE_MS, toasts } from "./index";

function receipt(over: Partial<ActionReceipt> = {}): ActionReceipt {
  return { kind: "Maintenance", created: [], note: null, requestedAt: null, ...over };
}

const problem: Problem = {
  type: "urn:kopiur:problem:forbidden",
  title: "Forbidden",
  status: 403,
  detail: "You may not suspend this schedule.",
  what: "You may not suspend this schedule.",
  why: "Your role grants no patch on snapshotschedules.",
  fix: "ask for patch on snapshotschedules in media",
  instance: "/api/v1/actions/suspend",
  kubeReason: null,
};

async function mount() {
  renderWithRouter(<Toaster />);
  const region = await screen.findByRole("region", { name: "Notifications" });
  // The clock is faked only once the router has rendered.
  vi.useFakeTimers();
  return region;
}

function advance(ms: number) {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
}

/** Let a toast that has run out finish leaving. */
function settle() {
  advance(EXIT_MS);
}

afterEach(() => {
  act(() => {
    toasts.clear();
    toastHost.set(null);
  });
  vi.useRealTimers();
});

describe("Toaster", () => {
  it("says an action that is complete on return is done, not requested", async () => {
    const region = await mount();
    act(() => {
      toasts.push({
        kind: "receipt",
        label: "Suspend policy media/nightly",
        done: "Policy media/nightly suspended",
        receipt: receipt({ note: "media/nightly is now suspended." }),
      });
    });
    const toast = within(region).getByRole("status");
    expect(toast).toHaveTextContent("Policy media/nightly suspended.");
    expect(toast).not.toHaveTextContent("requested");
    expect(toast).toHaveTextContent("is now suspended");
  });

  it("says an accepted action was requested, and leaves on its own", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Run maintenance on media/nas", receipt: receipt() });
    });
    const toast = within(region).getByRole("status");
    expect(toast).toHaveTextContent("Run maintenance on media/nas requested");
    expect(toast.querySelector(".toast__timer")).not.toBeNull();
    advance(RECEIPT_MS - 50);
    expect(within(region).queryByRole("status")).not.toBeNull();
    advance(1000);
    settle();
    expect(within(region).queryByRole("status")).toBeNull();
  });

  it("gives a receipt with a note longer, since there is more to read", async () => {
    const region = await mount();
    act(() => {
      toasts.push({
        kind: "receipt",
        label: "Delete snapshot media/x",
        receipt: receipt({ note: "held by the deletion breaker" }),
      });
    });
    advance(RECEIPT_MS + 500);
    expect(within(region).getByRole("status")).toHaveTextContent("held by the deletion breaker");
    advance(RECEIPT_WITH_NOTE_MS);
    settle();
    expect(within(region).queryByRole("status")).toBeNull();
  });

  it("stops the clock and the line while the pointer is on it", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Suspend", receipt: receipt() });
    });
    const toast = within(region).getByRole("status");
    advance(RECEIPT_MS - 2000);
    fireEvent.pointerEnter(toast);
    expect(toast).toHaveAttribute("data-paused", "true");
    advance(RECEIPT_MS * 3);
    expect(within(region).getByRole("status")).toBe(toast);
    fireEvent.pointerLeave(toast);
    expect(toast).not.toHaveAttribute("data-paused");
    // Only the time that was left runs out, not a fresh full duration.
    advance(1900);
    expect(within(region).queryByRole("status")).not.toBeNull();
    advance(200);
    settle();
    expect(within(region).queryByRole("status")).toBeNull();
  });

  it("keeps its line where it was across hovers: the line's start is fixed at mount", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Run", receipt: receipt() });
    });
    const toast = within(region).getByRole("status");
    const start = toast.style.getPropertyValue("--toast-elapsed");
    advance(3000);
    fireEvent.pointerEnter(toast);
    advance(1000);
    fireEvent.pointerLeave(toast);
    fireEvent.pointerEnter(toast);
    fireEvent.pointerLeave(toast);
    // A changed delay would move the running line by the time already spent.
    expect(toast.style.getPropertyValue("--toast-elapsed")).toBe(start);
  });

  it("moves into an open drawer without arriving again or restarting its line", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Run", receipt: receipt() });
    });
    advance(2000);
    const dialog = document.createElement("dialog");
    document.body.append(dialog);
    dialog.showModal();
    act(() => {
      toastHost.set(dialog);
    });
    const moved = within(dialog).getByRole("status");
    expect(region.isConnected).toBe(false);
    expect(moved).toHaveAttribute("data-arrived", "true");
    // Its line picks up where its clock is, not from the start.
    expect(moved.style.getPropertyValue("--toast-elapsed")).toBe("-2000ms");
    act(() => {
      toastHost.release(dialog);
    });
    dialog.remove();
    expect(screen.getByRole("status")).toHaveAttribute("data-arrived", "true");
    // And only the time that was left runs out.
    advance(RECEIPT_MS - 2000 - 100);
    expect(screen.queryByRole("status")).not.toBeNull();
    advance(200);
    settle();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("renders in the top drawer of a stack, and in the one beneath once it closes", async () => {
    await mount();
    act(() => {
      toasts.push({ kind: "problem", label: "Suspend", problem });
    });
    const lower = document.createElement("dialog");
    const upper = document.createElement("dialog");
    document.body.append(lower, upper);
    lower.showModal();
    upper.showModal();
    act(() => {
      toastHost.set(lower);
      toastHost.set(upper);
    });
    expect(within(upper).getByRole("alert")).toBeInTheDocument();
    expect(within(lower).queryByRole("alert")).toBeNull();
    act(() => {
      toastHost.release(upper);
    });
    upper.remove();
    expect(within(lower).getByRole("alert")).toBeInTheDocument();
    act(() => {
      toastHost.release(lower);
    });
    lower.remove();
    expect(screen.getByRole("alert")).toBeInTheDocument();
  });

  it("slides the drawer without a transform, so a toast inside it stays in its corner", () => {
    // A transformed ancestor becomes the box a fixed element is placed in: the
    // toasts inside the drawer would ride along as it slides in and out.
    const css = readStyles();
    for (const frames of ["side-panel-in", "side-panel-out"]) {
      const body = new RegExp(`@keyframes ${frames} \\{([\\s\\S]*?)\\n\\}`).exec(css)?.[1];
      expect(body, frames).toBeDefined();
      expect(body, frames).not.toMatch(/transform|translate/);
    }
  });

  it("stops the clock while focus is inside it", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Resume", receipt: receipt() });
    });
    const toast = within(region).getByRole("status");
    act(() => {
      within(toast).getByRole("button", { name: "Dismiss notification" }).focus();
    });
    expect(toast).toHaveAttribute("data-paused", "true");
    advance(RECEIPT_MS * 2);
    expect(within(region).queryByRole("status")).not.toBeNull();
  });

  it("keeps a refusal until it is closed, with no timer line", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "problem", label: "Suspend schedule media/nightly", problem });
    });
    const alert = within(region).getByRole("alert");
    expect(alert).toHaveTextContent("You may not suspend this schedule.");
    expect(alert).toHaveTextContent("ask for patch on snapshotschedules in media");
    expect(alert).toHaveTextContent("Suspend schedule media/nightly");
    expect(alert.querySelector(".toast__timer")).toBeNull();
    advance(60_000);
    expect(within(region).getByRole("alert")).toBe(alert);
    fireEvent.click(within(alert).getByRole("button", { name: "Dismiss notification" }));
    advance(500);
    expect(within(region).queryByRole("alert")).toBeNull();
  });

  it("links what an action created", async () => {
    const region = await mount();
    act(() => {
      toasts.push({
        kind: "receipt",
        label: "Take a snapshot of nightly",
        receipt: receipt({
          kind: "Snapshot",
          created: [{ namespace: "media", name: "nightly-31" }],
        }),
      });
    });
    expect(within(region).getByRole("link", { name: /nightly-31/ })).toBeInTheDocument();
  });

  it("says when it was requested, titled with the local instant", async () => {
    const region = await mount();
    const at = new Date(Date.now() - 5 * 60_000).toISOString();
    act(() => {
      toasts.push({
        kind: "receipt",
        label: "Run maintenance",
        receipt: receipt({ requestedAt: at }),
      });
    });
    const time = within(region).getByRole("status").querySelector("time");
    expect(time).toHaveAttribute("datetime", at);
    expect(time).toHaveAttribute("title", formatTimestamp(at));
    expect(time).toHaveTextContent("5m ago");
  });

  it("omits the request time when the receipt carries none", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "Run maintenance", receipt: receipt() });
    });
    expect(within(region).getByRole("status").querySelector("time")).toBeNull();
  });

  it("stacks toasts newest last", async () => {
    const region = await mount();
    act(() => {
      toasts.push({ kind: "receipt", label: "First", receipt: receipt() });
      toasts.push({ kind: "receipt", label: "Second", receipt: receipt() });
    });
    expect(
      within(region)
        .getAllByRole("status")
        .map((t) => t.textContent),
    ).toEqual([expect.stringContaining("First"), expect.stringContaining("Second")]);
  });
});
