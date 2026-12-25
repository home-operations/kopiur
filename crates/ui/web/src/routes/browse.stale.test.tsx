import { act, screen, waitFor } from "@testing-library/react";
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
