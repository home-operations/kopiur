import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import type { Me, SessionInfo } from "../api/types";
import {
  ME,
  calledPaths,
  forbiddenProblem,
  jsonResponse,
  mountApp,
  problemResponse,
} from "../test-utils";
import { browsed } from "../components/browse/browsed";
import {
  ROUTE,
  SESSION_PATH,
  TREE_PATH,
  expiringIn,
  SESSION,
  sessionRequired,
  mockBrowse,
  running,
  table,
} from "../testing/browseFixtures";

describe("Snapshot file browser — the session", () => {
  it("renders the start prompt when GET …/session answers 404 session-required", async () => {
    // Addenda item 14: matched on the problem's TYPE. A screen keyed on the
    // status would have to know that this one 404 is not a missing snapshot.
    mockBrowse({});
    mountApp(ROUTE);
    expect(await screen.findByText("No browse session is running")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Start a browse session/ })).toBeInTheDocument();
  });

  it("says plainly, above the button, that the pod mounts the repository's credentials", async () => {
    // The whole reason this screen has a start prompt at all rather than
    // opening a session the moment it loads.
    mockBrowse({});
    mountApp(ROUTE);
    const panel = await screen.findByRole("region", { name: "Browse session" });
    expect(panel).toHaveTextContent(/mounts this repository[’']s credentials/);
    expect(panel).toHaveTextContent(/runs a pod in\s*media/);
    expect(panel).toHaveTextContent(/It runs as you/);
    expect(panel).toHaveTextContent(/pods\/exec/);
  });

  it("never asks for a listing while there is no session", async () => {
    // `…/tree` without one is a guaranteed 409; asking anyway would spend an
    // apiserver round trip to be told what the page already knows.
    mockBrowse({});
    mountApp(ROUTE);
    await screen.findByText("No browse session is running");
    expect(calledPaths().some((path) => path.startsWith(TREE_PATH))).toBe(false);
  });

  it("says a running session in one line: that it runs, when it expires, and a way to stop it", async () => {
    const live: SessionInfo = { ...SESSION, expiresAt: expiringIn(27) };
    mockBrowse({ session: { GET: () => jsonResponse(live) } });
    mountApp(ROUTE);
    expect(await screen.findByText("A browse session is running")).toBeInTheDocument();
    const panel = screen.getByRole("region", { name: "Browse session" });
    expect(within(panel).getByText("in 27m")).toHaveAttribute("datetime", live.expiresAt);
    expect(within(panel).getByRole("button", { name: /Stop the session/ })).toBeInTheDocument();
    // One line: no heading of its own, and the pod's particulars are not spelled out.
    expect(within(panel).queryByRole("heading")).toBeNull();
    expect(panel).not.toHaveTextContent("kopiur-browse-nas-abcde");
    // What the session costs is still on the line, not behind a click.
    expect(panel).toHaveTextContent(/credentials mounted/);
    // Stopping ends something but destroys nothing: not the red button, and not a second primary.
    const stop = within(panel).getByRole("button", { name: /Stop the session/ });
    expect(stop).not.toHaveClass("button--danger");
    expect(stop).not.toHaveClass("button--primary");
  });

  it("keeps the session's Job, pod and namespace a click away", async () => {
    mockBrowse({ session: { GET: () => jsonResponse({ ...SESSION, expiresAt: expiringIn(27) }) } });
    mountApp(ROUTE);
    const panel = await screen.findByRole("region", { name: "Browse session" });
    const details = within(panel).getByRole("button", { name: "Session details" });
    expect(details).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(details);
    const facts = within(panel).getByRole("group", { name: "Session details" });
    expect(facts).toHaveTextContent("kopiur-browse-nas");
    expect(facts).toHaveTextContent("kopiur-browse-nas-abcde");
    expect(facts).toHaveTextContent(/holding this repository open with its credentials mounted/);
  });

  it("puts the files straight under the session line, with no paragraph between", async () => {
    mockBrowse({ session: running() });
    mountApp(ROUTE);
    await table();
    const main = document.querySelector("#main") ?? document.body;
    expect(main).not.toHaveTextContent("read from the repository through a browse session");
  });

  it("marks a session whose deadline has already passed rather than counting up quietly", async () => {
    mockBrowse({ session: { GET: () => jsonResponse({ ...SESSION, expiresAt: expiringIn(-6) }) } });
    mountApp(ROUTE);
    expect(await screen.findByText(/it may already be gone/)).toBeInTheDocument();
  });

  it("reports no deadline rather than inventing one when expiresAt is absent", async () => {
    mockBrowse({ session: { GET: () => jsonResponse({ ...SESSION, expiresAt: null }) } });
    mountApp(ROUTE);
    expect(await screen.findByText(/no deadline published/)).toBeInTheDocument();
  });

  it("starts a session on the button, and the panel flips to running", async () => {
    let started = false;
    mockBrowse({
      session: {
        GET: () => (started ? jsonResponse(SESSION) : problemResponse(sessionRequired(404))),
        POST: () => {
          started = true;
          return jsonResponse(SESSION, 201);
        },
      },
    });
    mountApp(ROUTE);
    await userEvent.click(await screen.findByRole("button", { name: /Start a browse session/ }));
    expect(await screen.findByText("A browse session is running")).toBeInTheDocument();
    expect(await table()).toBeInTheDocument();
  });

  it("tells the sidebar when a start fails, and when the next one succeeds", async () => {
    let fail = true;
    mockBrowse({
      session: {
        GET: () => (fail ? problemResponse(sessionRequired(404)) : jsonResponse(SESSION)),
        POST: () => {
          if (fail) return problemResponse(forbiddenProblem("create jobs in media", SESSION_PATH));
          return jsonResponse(SESSION, 201);
        },
      },
    });
    mountApp(ROUTE);
    await userEvent.click(await screen.findByRole("button", { name: /Start a browse session/ }));
    expect(browsed.get().snapshot).toBe("media/nightly-1");
    await waitFor(() => {
      expect(browsed.get().failedStart).toBe("media/nightly-1");
    });
    fail = false;
    await userEvent.click(screen.getByRole("button", { name: /Start a browse session/ }));
    await waitFor(() => {
      expect(browsed.get().failedStart).toBeNull();
    });
  });

  it("stops a session on a 204 with an empty body without throwing", async () => {
    // Addenda item 18: a blanket JSON.parse would throw on the first click.
    let live = true;
    mockBrowse({
      session: {
        GET: () => (live ? jsonResponse(SESSION) : problemResponse(sessionRequired(404))),
        DELETE: () => {
          live = false;
          return new Response(null, { status: 204 });
        },
      },
    });
    mountApp(ROUTE);
    await userEvent.click(await screen.findByRole("button", { name: /Stop the session/ }));
    expect(await screen.findByText("No browse session is running")).toBeInTheDocument();
    expect(screen.queryByText(/not JSON/)).toBeNull();
  });

  it("renders the start prompt — not a failure — when a LISTING answers 409 session-required", async () => {
    // The other half of addenda item 14, and the harder half: the session
    // query's cached 200 is stale, and the read is what found out.
    mockBrowse({
      session: running(),
      tree: () => problemResponse(sessionRequired(409)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("The browse session has ended")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Start a browse session/ })).toBeInTheDocument();
    expect(screen.queryByText("A browse session is running")).toBeNull();
  });

  it("disables both controls with the reason when the identity holds neither grant", async () => {
    const viewer: Me = {
      ...ME,
      user: "bob",
      can: { ...ME.can, createSessionJobs: false, execSessions: false },
    };
    mockBrowse({ me: viewer });
    mountApp(ROUTE);
    // The reason starts as "your permissions have not loaded yet" — itself
    // correct, and never an RBAC verdict the console has not received — so
    // wait for `/me` to answer before reading the real one.
    await screen.findByText(/Start browse sessions is not permitted for bob/);
    const start = screen.getByRole("button", { name: /Start a browse session/ });
    expect(start).toHaveAttribute("aria-disabled", "true");
    expect(start).toHaveAccessibleDescription(/Start browse sessions is not permitted for bob/);
    expect(start).toHaveAccessibleDescription(/kopiur-ui-user or kopiur-ui-editor/);
  });

  it("renders a refused session read as not permitted, never as the start prompt", async () => {
    // A 403 is not "there is no session"; the question could not be put.
    mockBrowse({
      session: { GET: () => problemResponse(forbiddenProblem("listing Jobs", SESSION_PATH)) },
    });
    mountApp(ROUTE);
    expect(await screen.findByText(/Not permitted to view/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Start a browse session/ })).toBeNull();
  });
});

describe("Browse — the old address", () => {
  it("lands on Browse with the same snapshot, directory and scope", async () => {
    mockBrowse({ session: running() });
    const { router } = mountApp("/snapshots/media/nightly-1/browse?path=etc&namespace=media");
    await screen.findByRole("region", { name: "Snapshot being browsed" });
    expect(router.state.location.pathname).toBe("/browse");
    expect(router.state.location.search).toEqual({
      namespace: "media",
      snapshot: "media/nightly-1",
      path: "etc",
    });
  });
});
