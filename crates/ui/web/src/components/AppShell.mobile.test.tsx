import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../api/problem";
import { readStyles, stripComments } from "../testing/css";
import { fetchMock, mockShell, mountAt } from "./AppShell.test-utils";

beforeEach(() => {
  fetchMock.resetMocks();
  problemBanner.dismiss();
});

async function openMenu() {
  const user = userEvent.setup();
  const menu = await screen.findByRole("button", { name: "Navigation" });
  await user.click(menu);
  expect(menu).toHaveAttribute("aria-expanded", "true");
  return { user, menu };
}

describe("AppShell — the navigation drawer below 900px", () => {
  it("closes when a section is chosen", async () => {
    mockShell();
    const router = mountAt("/snapshots");
    const { user, menu } = await openMenu();
    const nav = screen.getByRole("navigation", { name: "Primary" });
    await user.click(within(nav).getByRole("link", { name: "Policies" }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/policies");
    });
    expect(menu).toHaveAttribute("aria-expanded", "false");
  });

  it("closes when the section it is already on is chosen", async () => {
    mockShell();
    mountAt("/snapshots");
    const { user, menu } = await openMenu();
    const nav = screen.getByRole("navigation", { name: "Primary" });
    await user.click(within(nav).getByRole("link", { name: "Snapshots" }));
    await waitFor(() => {
      expect(menu).toHaveAttribute("aria-expanded", "false");
    });
  });

  it("does not come back open on Back", async () => {
    mockShell();
    const router = mountAt("/snapshots");
    const { user, menu } = await openMenu();
    const nav = screen.getByRole("navigation", { name: "Primary" });
    await user.click(within(nav).getByRole("link", { name: "Policies" }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/policies");
    });
    act(() => {
      router.history.back();
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe("/snapshots");
    });
    expect(menu).toHaveAttribute("aria-expanded", "false");
  });

  it("closes on a tap outside it, and stays open for one inside", async () => {
    mockShell();
    mountAt("/snapshots");
    const { user, menu } = await openMenu();
    await user.click(screen.getByRole("searchbox", { name: "Find an object" }));
    expect(menu).toHaveAttribute("aria-expanded", "true");
    await user.click(screen.getByRole("heading", { level: 1 }));
    expect(menu).toHaveAttribute("aria-expanded", "false");
  });

  it("is out of the tab order and the accessibility tree while closed", () => {
    // jsdom applies no media query, so the rule is read where it is written:
    // parked off screen the sidebar is hidden outright (a transform alone
    // leaves every link in it focusable), and shown again only while open.
    const css = stripComments(readStyles());
    const narrow = css.slice(css.indexOf("@media (max-width: 900px)"));
    const closed = /\n {2}\.sidebar \{([^}]*)\}/.exec(narrow)?.[1] ?? "";
    expect(closed).toMatch(/visibility:\s*hidden/);
    const open = /\.shell\[data-nav-open="true"\] \.sidebar \{([^}]*)\}/.exec(narrow)?.[1] ?? "";
    expect(open).toMatch(/visibility:\s*visible/);
  });
});

describe("AppShell — the page title", () => {
  it("names the section and the scope, and follows navigation", async () => {
    mockShell();
    const router = mountAt("/snapshots?namespace=media");
    await screen.findByRole("heading", { level: 1 });
    expect(document.title).toBe("Snapshots · media · Kopiur");
    await act(() => router.navigate({ to: "/policies" }));
    await waitFor(() => {
      expect(document.title).toBe("Policies · all namespaces · Kopiur");
    });
  });

  it("titles the overview too", async () => {
    mockShell();
    mountAt("/");
    await screen.findByRole("heading", { level: 1 });
    expect(document.title).toBe("Overview · all namespaces · Kopiur");
  });
});

describe("AppShell — the user menu", () => {
  async function openUser() {
    const user = userEvent.setup();
    const summary = await screen.findByText("alice", { selector: ".identity__user" });
    const details = summary.closest("details");
    if (details === null) throw new Error("no user menu");
    await user.click(summary);
    expect(details.open).toBe(true);
    return { user, details };
  }

  it("closes on Escape and hands focus back to its button", async () => {
    mockShell();
    mountAt("/snapshots");
    const { user, details } = await openUser();
    await user.keyboard("{Escape}");
    expect(details.open).toBe(false);
    expect(details.querySelector("summary")).toHaveFocus();
  });

  it("closes on a click outside it, and not on one inside", async () => {
    mockShell();
    mountAt("/snapshots");
    const { user, details } = await openUser();
    await user.click(within(details).getByText("Theme"));
    expect(details.open).toBe(true);
    await user.click(screen.getByRole("heading", { level: 1 }));
    expect(details.open).toBe(false);
  });
});
