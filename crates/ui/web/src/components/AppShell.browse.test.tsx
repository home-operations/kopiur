import { screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { problemBanner } from "../api/problem";
import { setThemePreference } from "../util/theme";
import { alice, fetchMock, mockShell, mountAt } from "./AppShell.test-utils";
import { browsed } from "./browse/browsed";

beforeEach(() => {
  fetchMock.resetMocks();
  problemBanner.dismiss();
  setThemePreference("system");
});

afterEach(() => {
  setThemePreference("system");
});

describe("AppShell", () => {
  describe("the Browse line", () => {
    const SESSION = "/api/v1/snapshots/media/nightly-1/session";

    /** The shell, with the session read answering `session`. */
    function mockSession(session: () => Response) {
      mockShell();
      fetchMock.mockResponse((request) => {
        const url = new URL(request.url, "http://localhost");
        if (url.pathname === SESSION) return Promise.resolve(session());
        const body = url.pathname === "/api/v1/me" ? JSON.stringify(alice) : "[]";
        return Promise.resolve(
          new Response(body, { status: 200, headers: { "content-type": "application/json" } }),
        );
      });
    }

    const json = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { "content-type": "application/json" },
      });
    const none = () =>
      json(
        {
          type: "urn:kopiur:problem:session-required",
          title: "Session required",
          status: 404,
          detail: "none",
          what: "none",
          why: "none",
          fix: "start one",
          instance: null,
          kubeReason: null,
        },
        404,
      );

    async function line() {
      const nav = await screen.findByRole("navigation", { name: "Primary" });
      const link = within(nav).getByRole("link", { name: "Browse" });
      return { link, mark: () => link.querySelector("[data-browse]") };
    }

    it("shows nothing while nothing is browsed", async () => {
      mockShell();
      mountAt("/");
      const { link, mark } = await line();
      expect(mark()).toBeNull();
      expect(link).toHaveAccessibleDescription("No session running");
    });

    it("says live while a session runs on the snapshot Browse is on", async () => {
      browsed.browse("media/nightly-1");
      mockSession(() =>
        json({
          namespace: "media",
          job: "kopiur-browse-nas",
          pod: "kopiur-browse-nas-abcde",
          reused: true,
          expiresAt: null,
          downloadMaxBytes: 1,
          manifestMaxBytes: 1,
        }),
      );
      mountAt("/");
      const { link, mark } = await line();
      await waitFor(() => {
        expect(mark()).toHaveAttribute("data-browse", "active");
      });
      expect(mark()).toHaveTextContent("live");
      expect(mark()).toHaveAttribute("aria-hidden", "true");
      expect(link).toHaveAccessibleDescription("A browse session is running on media/nightly-1");
    });

    it("shows the failed icon and word when the last start on it failed", async () => {
      browsed.browse("media/nightly-1");
      browsed.started("media/nightly-1", false);
      mockSession(none);
      mountAt("/");
      const { link, mark } = await line();
      await waitFor(() => {
        expect(mark()).toHaveAttribute("data-browse", "failed");
      });
      // Never colour alone: the failed state is its icon and its word.
      const failed = mark()?.querySelector(".health[data-health='failed']");
      expect(failed?.querySelector("svg")).not.toBeNull();
      expect(failed).toHaveTextContent("failed");
      expect(link).toHaveAccessibleDescription("The last browse session on media/nightly-1 failed");
    });
  });
});
