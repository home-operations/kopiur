import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../api/problem";
import { setThemePreference } from "../util/theme";
import { alice, fetchMock, mockShell, mountAt } from "./AppShell.test-utils";
import { NAV_ITEMS, sectionFor } from "./nav";

beforeEach(() => {
  fetchMock.resetMocks();
  problemBanner.dismiss();
  setThemePreference("system");
});

afterEach(() => {
  setThemePreference("system");
});

describe("AppShell", () => {
  it("closes the navigation drawer on Escape and hands focus back to its button", async () => {
    mockShell();
    mountAt("/snapshots");
    const user = userEvent.setup();
    const menu = await screen.findByRole("button", { name: "Navigation" });
    await user.click(menu);
    expect(menu).toHaveAttribute("aria-expanded", "true");
    await user.keyboard("{Escape}");
    expect(menu).toHaveAttribute("aria-expanded", "false");
    expect(menu).toHaveFocus();
  });

  it("lists the eleven sections, marks the current one, and scopes the header to the namespace", async () => {
    mockShell();
    mountAt("/snapshots?namespace=prod");

    const nav = await screen.findByRole("navigation", { name: "Primary" });
    const links = within(nav).getAllByRole("link");
    expect(links.map((link) => link.textContent)).toEqual(NAV_ITEMS.map((item) => item.label));
    expect(links).toHaveLength(11);
    expect(within(nav).getByRole("link", { name: "Snapshots" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(within(nav).getByRole("link", { name: "Overview" })).not.toHaveAttribute("aria-current");
    // The scope travels with every link so a namespaced view stays namespaced.
    expect(within(nav).getByRole("link", { name: "Policies" })).toHaveAttribute(
      "href",
      "/policies?namespace=prod",
    );

    const heading = screen.getByRole("heading", { level: 1 });
    expect(heading).toHaveTextContent("Snapshots");
    expect(heading).toHaveTextContent("prod");
  });

  it("puts each kind's count and health beside its section, the failures first and in words", async () => {
    fetchMock.resetMocks();
    fetchMock.mockResponse((request) => {
      const url = new URL(request.url, "http://localhost");
      const body =
        url.pathname === "/api/v1/me"
          ? alice
          : url.pathname === "/api/v1/overview"
            ? {
                snapshotWindowHours: 24,
                generatedAt: "2026-10-08T12:00:00Z",
                kinds: [
                  {
                    kind: "repository",
                    total: 2,
                    byHealth: [
                      { health: "failed", count: 1 },
                      { health: "healthy", count: 1 },
                    ],
                  },
                  {
                    kind: "clusterRepository",
                    total: 1,
                    byHealth: [{ health: "healthy", count: 1 }],
                  },
                  { kind: "snapshotSchedule", total: 0, byHealth: [] },
                  { kind: "snapshotPolicy", total: 2, byHealth: [{ health: "healthy", count: 2 }] },
                ],
              }
            : [];
      return Promise.resolve(
        new Response(JSON.stringify(body), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
      );
    });
    mountAt("/policies?namespace=media");
    const nav = await screen.findByRole("navigation", { name: "Primary" });

    // The name stays the section's; the count and health are its description.
    const repositories = await within(nav).findByRole("link", {
      name: "Repositories",
      description: "3: 1 failed, 2 ok",
    });
    expect(repositories.querySelector(".nav-item__count")).toHaveTextContent("3");
    expect(repositories.querySelector(".health[data-health='failed']")).toHaveTextContent("1");
    // The figures are decoration over the description, and there is no bar.
    expect(repositories.querySelector(".nav-item__tally")).toHaveAttribute("aria-hidden", "true");
    expect(repositories.querySelector(".status-bar")).toBeNull();
    // A failing section links straight to what is failing, keeping the scope.
    expect(repositories).toHaveAttribute("href", "/repositories?health=failed&namespace=media");

    const policies = within(nav).getByRole("link", { name: "Policies", description: "2: 2 ok" });
    expect(policies.querySelector(".health")).toBeNull();
    expect(within(nav).getByRole("link", { name: "Schedules" })).toHaveAccessibleDescription(
      "none in scope",
    );
    for (const name of ["Overview", "Topology", "Doctor"]) {
      expect(within(nav).getByRole("link", { name }).querySelector(".nav-item__count")).toBeNull();
    }
  });

  it("shows no counts when the fleet overview could not be read", async () => {
    mockShell();
    mountAt("/doctor");
    const nav = await screen.findByRole("navigation", { name: "Primary" });
    expect(
      within(nav).getByRole("link", { name: "Repositories" }),
    ).not.toHaveAccessibleDescription();
    expect(nav.querySelector(".nav-item__count")).toBeNull();
  });

  it("groups the sections by family, and the group names are not links", async () => {
    mockShell();
    mountAt("/");
    const nav = await screen.findByRole("navigation", { name: "Primary" });
    for (const group of ["Storage", "Protection", "Data"]) {
      const label = within(nav).getByText(group);
      expect(label.closest("a")).toBeNull();
    }
    // The data itself reads before the recipes that protect it.
    const labels = [...nav.querySelectorAll(".nav-group__label")].map((label) => label.textContent);
    expect(labels).toEqual(["Storage", "Data", "Protection"]);
    const data = within(nav).getByText("Data").closest(".nav-group");
    expect(
      within(data as HTMLElement)
        .getAllByRole("link")
        .map((link) => link.textContent),
    ).toEqual(["Snapshots", "Browse", "Restores"]);
    // Every section leads with one monochrome glyph; no kind has a colour.
    const repositories = within(nav).getByRole("link", { name: "Repositories" });
    expect(repositories.querySelector(".nav-item__glyph svg")).not.toBeNull();
    expect(repositories.querySelector("[data-kind]")).toBeNull();
  });

  it("has no header bar: the sidebar holds the namespace switcher, search and user", async () => {
    mockShell();
    mountAt("/snapshots?namespace=prod");
    const sidebar = await screen.findByRole("complementary", { name: "Sections" });
    expect(within(sidebar).getByRole("button", { name: "Namespace: prod" })).toBeInTheDocument();
    expect(within(sidebar).getByRole("searchbox", { name: "Find an object" })).toBeInTheDocument();
    expect(
      await within(sidebar).findByText("alice", { selector: ".identity__user" }),
    ).toBeInTheDocument();
    expect(document.querySelector("header.header")).toBeNull();
  });

  it("lets the user override the OS theme and go back to following it", async () => {
    mockShell();
    // A placeholder section: the overview at "/" and the topology both have
    // reads of their own now, and these tests are about the shell, not the
    // route inside it.
    mountAt("/maintenance");
    const group = await screen.findByRole("group", { name: "Theme" });
    expect(within(group).getByRole("button", { name: "System" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(document.documentElement.dataset.theme).toBeUndefined();

    await userEvent.click(within(group).getByRole("button", { name: "Dark" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(within(group).getByRole("button", { name: "Dark" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(window.localStorage.getItem("kopiur-ui.theme")).toBe("dark");

    await userEvent.click(within(group).getByRole("button", { name: "System" }));
    expect(document.documentElement.dataset.theme).toBeUndefined();
    expect(window.localStorage.getItem("kopiur-ui.theme")).toBeNull();
  });

  it("puts a skip link first, and activating it moves focus to the content", async () => {
    mockShell();
    mountAt("/snapshots?namespace=prod");
    await screen.findByRole("navigation", { name: "Primary" });

    // Eleven controls sit before the content; the first Tab must land here.
    await userEvent.tab();
    const skip = screen.getByRole("link", { name: "Skip to content" });
    expect(skip).toHaveFocus();
    expect(skip).toHaveAttribute("href", "#main");

    await userEvent.keyboard("{Enter}");
    const main = screen.getByRole("main");
    expect(main).toHaveAttribute("id", "main");
    expect(main).toHaveFocus();
  });

  it("names every theme button independently of its visible label", async () => {
    // Below 560px the label span is display:none and the icon is aria-hidden,
    // so the name must come from aria-label. jsdom ignores media queries, so
    // this asserts the attribute the name is computed from, not the query.
    mockShell();
    mountAt("/");
    const group = await screen.findByRole("group", { name: "Theme" });
    for (const label of ["System", "Light", "Dark"]) {
      const button = within(group).getByRole("button", { name: label });
      expect(button).toHaveAttribute("aria-label", label);
      // Strip the visible label the way the media query would, and the name
      // must survive.
      for (const span of button.querySelectorAll("span")) {
        span.remove();
      }
      expect(button).toHaveAccessibleName(label);
    }
  });

  it("keeps the namespace when the wordmark is used to go home", async () => {
    mockShell();
    mountAt("/snapshots?namespace=prod");
    await screen.findByRole("navigation", { name: "Primary" });
    const brand = screen.getByRole("link", { name: /Kopiur/ });
    expect(brand).toHaveAttribute("href", "/?namespace=prod");
  });

  it("renders the not-found state for an address no route serves", async () => {
    mockShell();
    mountAt("/nowhere/at/all");
    await act(async () => {
      await Promise.resolve();
    });
    expect(await screen.findByText("No such page")).toBeInTheDocument();
  });
});

describe("sectionFor", () => {
  it("maps a deep link to its section and an unknown path to Overview", () => {
    expect(sectionFor("/snapshots/prod/nightly-1").label).toBe("Snapshots");
    expect(sectionFor("/repositories/cluster-repository/nas").label).toBe("Repositories");
    expect(sectionFor("/").label).toBe("Overview");
    expect(sectionFor("/nowhere").label).toBe("Overview");
    // An off-rail page has its own title without becoming an eleventh section.
    expect(sectionFor("/gates").label).toBe("Gates");
    expect(NAV_ITEMS.map((item) => item.to)).not.toContain("/gates");
  });
});
