import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { calledPaths, jsonResponse, mountApp, pickOption, problemResponse } from "../test-utils";
import {
  ROUTE,
  SESSION_PATH,
  kopiurProblem,
  row,
  detail,
  page,
  mockBrowse,
} from "../testing/browseFixtures";

describe("Browse — the snapshot being browsed", () => {
  // Every page above browsed nightly-1, and the tab remembers it.
  beforeEach(() => {
    window.sessionStorage.clear();
  });
  afterEach(() => {
    window.sessionStorage.clear();
    vi.restoreAllMocks();
  });

  it("starts on the picker when no snapshot is named, and asks for no session", async () => {
    mockBrowse({});
    mountApp("/browse");
    expect(await screen.findByText("Pick a snapshot to browse")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Snapshot: Choose a snapshot" })).toBeInTheDocument();
    expect(calledPaths().some((path) => path.includes("/session"))).toBe(false);
  });

  it("browses the snapshot picked, naming it in the address and asking for its session", async () => {
    const user = userEvent.setup();
    mockBrowse({
      list: (url) => {
        // Only snapshots that hold files are offered.
        expect(url.searchParams.get("phase")).toBe("succeeded,discovered");
        return jsonResponse(page([row(), row({ name: "nightly-0", policy: "weekly" })]));
      },
    });
    const { router } = mountApp("/browse");
    await screen.findByText("Pick a snapshot to browse");
    await pickOption(user, "Snapshot", "nightly-1");
    expect(router.state.location.pathname).toBe("/browse");
    expect(router.state.location.search).toEqual({ snapshot: "media/nightly-1" });
    expect(
      await screen.findByRole("button", { name: "Start a browse session" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Snapshot: nightly-1" })).toBeInTheDocument();
    expect(calledPaths()).toContain(SESSION_PATH);
  });

  it("says which snapshot it is: its policy, repository and size, and a way to its details", async () => {
    mockBrowse({});
    mountApp(ROUTE);
    const head = await screen.findByRole("region", { name: "Snapshot being browsed" });
    await within(head).findByText("nightly", { selector: ".mono" });
    expect(head.querySelector('dl[aria-label="About this snapshot"]')).toHaveTextContent(
      "Policynightly",
    );
    expect(head).toHaveTextContent("Repositorynas");
    expect(head).toHaveTextContent("4.0 MiB");
    // The details open in the drawer, over this page.
    expect(
      within(head)
        .getByRole("link", { name: /Details/ })
        .getAttribute("href"),
    ).toBe("/browse?snapshot=media%2Fnightly-1&inspect=snapshot%2Fmedia%2Fnightly-1");
  });

  it("says when the snapshot's details could not be read, with a retry, and still browses", async () => {
    let fail = true;
    mockBrowse({
      detail: () =>
        fail
          ? problemResponse(kopiurProblem("upstream", 502, "The API server did not answer."))
          : jsonResponse(detail()),
    });
    mountApp(ROUTE);
    const head = await screen.findByRole("region", { name: "Snapshot being browsed" });
    expect(
      await within(head).findByText("Could not load the details of nightly-1"),
    ).toBeInTheDocument();
    // The failed read does not hold the session up.
    expect(
      await screen.findByRole("button", { name: /Start a browse session/ }),
    ).toBeInTheDocument();
    fail = false;
    await userEvent.click(within(head).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(head.querySelector('dl[aria-label="About this snapshot"]')).toHaveTextContent(
        "Policynightly",
      );
    });
    expect(within(head).queryByText("Could not load the details of nightly-1")).toBeNull();
  });

  it("names an address that is not a snapshot rather than dropping it", async () => {
    mockBrowse({});
    mountApp("/browse?snapshot=nightly-1");
    expect(await screen.findByText("That is not a snapshot address")).toBeInTheDocument();
    expect(screen.getByText("nightly-1", { selector: ".mono" })).toBeInTheDocument();
    expect(calledPaths().some((path) => path.includes("/session"))).toBe(false);
  });

  it("says why a snapshot cannot be browsed, and never offers a session for it", async () => {
    mockBrowse({
      detail: () =>
        jsonResponse(
          detail({
            browsable: false,
            browseBlocker: "This backup failed, so it wrote no snapshot to browse.",
          }),
        ),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("nightly-1 cannot be browsed")).toBeInTheDocument();
    expect(screen.getByText(/wrote no snapshot to browse/)).toBeInTheDocument();
    // The sidebar may still read whether a session runs; the page offers none.
    expect(screen.queryByRole("button", { name: /Start a browse session/ })).toBeNull();
    expect(screen.queryByText("No browse session is running")).toBeNull();
  });

  it("comes back to the snapshot it last browsed when opened from the sidebar", async () => {
    mockBrowse({});
    window.sessionStorage.setItem("kopiur.browse.snapshot", "media/nightly-1");
    const { router } = mountApp("/browse?namespace=media");
    expect(await screen.findByRole("button", { name: "Snapshot: nightly-1" })).toBeInTheDocument();
    expect(router.state.location.search).toEqual({
      namespace: "media",
      snapshot: "media/nightly-1",
    });
  });

  it("remembers what it browses for the next visit", async () => {
    mockBrowse({});
    mountApp(ROUTE);
    await screen.findByRole("button", { name: "Snapshot: nightly-1" });
    expect(window.sessionStorage.getItem("kopiur.browse.snapshot")).toBe("media/nightly-1");
  });

  it("still starts on the picker when storage refuses to be read", async () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    mockBrowse({});
    mountApp("/browse");
    expect(await screen.findByText("Pick a snapshot to browse")).toBeInTheDocument();
  });
});
