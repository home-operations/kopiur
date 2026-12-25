import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { jsonResponse, mountApp, problemResponse } from "../test-utils";
import {
  ROUTE,
  SESSION,
  kopiurProblem,
  listing,
  mockBrowse,
  sessionRequired,
  table,
} from "../testing/browseFixtures";

const SESSION_KEY = ["snapshots", "media", "nightly-1", "session"];
const TREE_KEY = ["snapshots", "media", "nightly-1", "tree"];

describe("Browse — a refresh that fails", () => {
  it("keeps the running session and the listing when the session read blips", async () => {
    let failing = false;
    mockBrowse({
      session: {
        GET: () =>
          failing ? problemResponse(kopiurProblem("unavailable", 503)) : jsonResponse(SESSION),
      },
    });
    const { client } = mountApp(ROUTE);
    expect(await table()).toBeInTheDocument();
    failing = true;
    await act(() => client.refetchQueries({ queryKey: SESSION_KEY, exact: true }));
    expect(await screen.findByText(/Could not refresh; showing data from/)).toBeInTheDocument();
    expect(screen.getByText("A browse session is running")).toBeInTheDocument();
    expect(await table()).toBeInTheDocument();
    expect(screen.queryByText(/Could not load/)).toBeNull();
  });

  it("keeps the directory on screen when its own refresh blips", async () => {
    let failing = false;
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      tree: () =>
        failing ? problemResponse(kopiurProblem("unavailable", 503)) : jsonResponse(listing()),
    });
    const { client } = mountApp(ROUTE);
    expect(await table()).toBeInTheDocument();
    failing = true;
    await act(() => client.refetchQueries({ queryKey: TREE_KEY }));
    expect(await screen.findByText(/Could not refresh; showing data from/)).toBeInTheDocument();
    expect(await table()).toBeInTheDocument();
    expect(screen.queryByText(/Could not load/)).toBeNull();
  });

  it("still ends the session when a listing refresh finds it gone", async () => {
    let gone = false;
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      tree: () => (gone ? problemResponse(sessionRequired(409)) : jsonResponse(listing())),
    });
    const { client } = mountApp(ROUTE);
    expect(await table()).toBeInTheDocument();
    gone = true;
    await act(() => client.refetchQueries({ queryKey: TREE_KEY }));
    expect(await screen.findByText("The browse session has ended")).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByRole("table", { name: "Entries in the snapshot" })).toBeNull();
    });
  });
});

describe("Browse — restarting a session that ended", () => {
  it("drops the old listing's failure, so the new session shows its files", async () => {
    let restarted = false;
    mockBrowse({
      session: {
        GET: () => jsonResponse(SESSION),
        POST: () => {
          restarted = true;
          return jsonResponse(SESSION, 201);
        },
      },
      tree: () => (restarted ? jsonResponse(listing()) : problemResponse(sessionRequired(409))),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("The browse session has ended")).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: /Start a browse session/ }));
    expect(await table()).toBeInTheDocument();
    expect(screen.getByText("A browse session is running")).toBeInTheDocument();
    expect(screen.queryByText("The browse session has ended")).toBeNull();
  });

  it("drops a listing failure that was not about the session, too", async () => {
    let restarted = false;
    let live = true;
    mockBrowse({
      session: {
        GET: () => (live ? jsonResponse(SESSION) : problemResponse(sessionRequired(404))),
        POST: () => {
          restarted = true;
          live = true;
          return jsonResponse(SESSION, 201);
        },
      },
      tree: () =>
        restarted ? jsonResponse(listing()) : problemResponse(kopiurProblem("exec-failed", 502)),
    });
    const { client } = mountApp(ROUTE);
    expect(await screen.findByText(/Could not load the contents of/)).toBeInTheDocument();
    // The session then ends, and is started again.
    live = false;
    await act(() => client.refetchQueries({ queryKey: SESSION_KEY, exact: true }));
    fireEvent.click(await screen.findByRole("button", { name: /Start a browse session/ }));
    expect(await table()).toBeInTheDocument();
    expect(screen.queryByText(/Could not load the contents of/)).toBeNull();
  });
});
