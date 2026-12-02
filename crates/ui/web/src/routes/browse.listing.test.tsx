import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import {
  bodyRows,
  calledPaths,
  forbiddenProblem,
  jsonResponse,
  mountApp,
  nth,
  problemResponse,
} from "../test-utils";
import {
  ROUTE,
  TREE_PATH,
  FILE_PATH,
  SESSION,
  ENTRIES,
  listing,
  kopiurProblem,
  mockBrowse,
  running,
  table,
} from "../testing/browseFixtures";

describe("Snapshot file browser — the listing", () => {
  it("lists a directory once a session is running, and asks for the root by default", async () => {
    mockBrowse({ session: running() });
    mountApp(ROUTE);
    expect(bodyRows(await table())).toHaveLength(3);
    expect(calledPaths()).toContain(`${TREE_PATH}?path=&offset=0`);
  });

  it("walks into a directory by its link and lists the child path", async () => {
    mockBrowse({
      session: running(),
      tree: (url) =>
        jsonResponse(
          url.searchParams.get("path") === "log"
            ? listing({ path: "log", entries: [nth(ENTRIES, 1)], total: 1 })
            : listing(),
        ),
    });
    mountApp(ROUTE);
    await userEvent.click(await screen.findByRole("link", { name: "log" }));
    expect(await table("Entries in log")).toBeInTheDocument();
    expect(calledPaths()).toContain(`${TREE_PATH}?path=log&offset=0`);
    // And the trail back is on the page.
    expect(screen.getByRole("link", { name: "nightly-1" })).toHaveAttribute("href", ROUTE);
  });

  it("pages with the window stated in entries, not in page numbers", async () => {
    mockBrowse({
      session: running(),
      tree: (url) => {
        const offset = Number(url.searchParams.get("offset") ?? "0");
        return jsonResponse(listing({ offset, total: 12043, limit: 500 }));
      },
    });
    mountApp(ROUTE);
    await table();
    const pager = screen.getByRole("navigation", { name: "Directory pages" });
    expect(pager).toHaveTextContent("Showing 1–3 of 12043");
    expect(within(pager).queryByRole("link", { name: /Previous/ })).toBeNull();
    expect(within(pager).getByRole("link", { name: /Next/ })).toHaveAttribute(
      "href",
      `${ROUTE}&offset=3`,
    );
  });

  it("steps forward and back, and the previous link returns to the first page", async () => {
    mockBrowse({
      session: running(),
      tree: (url) => {
        const offset = Number(url.searchParams.get("offset") ?? "0");
        return jsonResponse(listing({ offset, total: 12043, limit: 500 }));
      },
    });
    mountApp(`${ROUTE}&offset=500`);
    await table();
    const pager = screen.getByRole("navigation", { name: "Directory pages" });
    expect(pager).toHaveTextContent("Showing 501–503 of 12043");
    expect(within(pager).getByRole("link", { name: /Previous/ })).toHaveAttribute("href", ROUTE);
    expect(calledPaths()).toContain(`${TREE_PATH}?path=&offset=500`);
  });

  it("offers no next page once the window reaches the total", async () => {
    mockBrowse({ session: running() });
    mountApp(ROUTE);
    await table();
    const pager = screen.getByRole("navigation", { name: "Directory pages" });
    expect(within(pager).queryByRole("link", { name: /Next/ })).toBeNull();
  });

  it("renders an empty directory as a fact about the snapshot, not as a failure", async () => {
    mockBrowse({
      session: running(),
      tree: () => jsonResponse(listing({ entries: [], total: 0 })),
    });
    mountApp(ROUTE);
    expect(await screen.findByText(/The snapshot root is empty/)).toBeInTheDocument();
  });

  it("refuses a ?path= the server would refuse, naming the value, without asking for it", async () => {
    mockBrowse({ session: running() });
    mountApp(`${ROUTE}&path=..%2F..%2Fetc`);
    expect(await screen.findByText("That path cannot be browsed")).toBeInTheDocument();
    expect(screen.getByText("../../etc")).toBeInTheDocument();
    expect(calledPaths().some((path) => path.startsWith(TREE_PATH))).toBe(false);
  });
});

describe("Snapshot file browser — downloads", () => {
  it("renders a downloadable file as an anchor and never fetches …/file", async () => {
    mockBrowse({ session: running() });
    mountApp(ROUTE);
    await table();
    const link = screen.getByRole("link", { name: "Download app.log" });
    expect(link.tagName).toBe("A");
    expect(link).toHaveAttribute("href", `${FILE_PATH}?path=app.log`);
    // The point of the anchor: the file never passes through the SPA's heap.
    expect(calledPaths().some((path) => path.startsWith(FILE_PATH))).toBe(false);
  });

  it("disables an oversized entry with its reason BEFORE the link can be clicked", async () => {
    // Addenda item 20: the server's 413 arrives on a navigation, so it would
    // be rendered by the browser as a tab of JSON the SPA never sees.
    mockBrowse({ session: running() });
    mountApp(ROUTE);
    await table();
    const refused = await screen.findByRole("button", { name: /Download core\.img/ });
    expect(refused).toHaveAttribute("aria-disabled", "true");
    expect(refused).toHaveAccessibleDescription(/core\.img is 512\.0 MiB/);
    expect(refused).toHaveAccessibleDescription(/above this deployment's download limit/);
    expect(screen.queryByRole("link", { name: /Download core\.img/ })).toBeNull();
    // And the short form is on screen, not behind a hover a ledger would clip.
    expect(screen.getByText("over 100.0 MiB")).toBeInTheDocument();
  });

  it("takes the limit from the listing's own session, so a re-configured server is honoured", async () => {
    mockBrowse({
      session: running(),
      tree: () =>
        jsonResponse(listing({ session: { ...SESSION, downloadMaxBytes: 1024 * 1024 * 1024 } })),
    });
    mountApp(ROUTE);
    await table();
    expect(screen.getByRole("link", { name: "Download core.img" })).toHaveAttribute(
      "href",
      `${FILE_PATH}?path=core.img`,
    );
  });
});

describe("Snapshot file browser — refused reads", () => {
  it("renders a 422 directory-too-large with no retry and a way up a level", async () => {
    // Retrying re-buffers the same oversized manifest; the parent might not be.
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("directory-too-large", 422)),
    });
    mountApp(`${ROUTE}&path=var%2Fspool`);
    expect(await screen.findByText("a directory-too-large answer")).toBeInTheDocument();
    expect(screen.getByText("how to fix directory-too-large")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.getByRole("link", { name: /Up one level/ })).toHaveAttribute(
      "href",
      `${ROUTE}&path=var`,
    );
  });

  it("renders a 422 catalog-too-large with no retry and no way up — the repository is the cause", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("catalog-too-large", 422)),
    });
    mountApp(`${ROUTE}&path=var`);
    expect(await screen.findByText("a catalog-too-large answer")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.queryByRole("link", { name: /Up one level/ })).toBeNull();
  });

  it("renders a 429 too-many-requests with a retry, because it clears on its own", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("too-many-requests", 429)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("a too-many-requests answer")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("renders a 413 download-too-large reaching a fetch route as the problem it is", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("download-too-large", 413)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("a download-too-large answer")).toBeInTheDocument();
    expect(screen.getByText("how to fix download-too-large")).toBeInTheDocument();
  });

  it("renders a 422 download-size-unknown reaching a fetch route as the problem it is", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("download-size-unknown", 422)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("a download-size-unknown answer")).toBeInTheDocument();
  });

  it("renders a refused listing as not permitted", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(forbiddenProblem("exec into the session pod", TREE_PATH)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText(/Not permitted to view/)).toBeInTheDocument();
    // The session panel stays: the session is real, the read was refused.
    expect(screen.getByText("A browse session is running")).toBeInTheDocument();
  });

  it("does not read an unrelated 409 as session-required", async () => {
    mockBrowse({
      session: running(),
      tree: () => problemResponse(kopiurProblem("conflict", 409)),
    });
    mountApp(ROUTE);
    expect(await screen.findByText("a conflict answer")).toBeInTheDocument();
    expect(screen.queryByText("The browse session has ended")).toBeNull();
  });
});
