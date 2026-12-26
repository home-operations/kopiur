import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import {
  calledPaths,
  jsonResponse,
  notifications,
  problemResponse,
  renderWithClient,
} from "../../test-utils";
import {
  FILE_PATH,
  SESSION,
  SESSION_PATH,
  kopiurProblem,
  mockBrowse,
  sessionRequired,
} from "../../testing/browseFixtures";
import { DownloadButton } from "./DownloadButton";

const HREF = `${FILE_PATH}?path=var%2Fapp.log`;

function mount() {
  renderWithClient(
    <DownloadButton namespace="media" name="nightly-1" path="var/app.log" label="app.log" />,
  );
  return screen.findByRole("link", { name: "Download app.log" });
}

/** The hidden frames a download was started in. */
const frames = () => Array.from(document.querySelectorAll<HTMLIFrameElement>("iframe"));

/** Click, and report whether the browser was left to follow the link. */
function click(link: HTMLElement, init: MouseEventInit = {}): boolean {
  return fireEvent.click(link, { button: 0, ...init });
}

// jsdom gives a frame no document at all. A browser gives it a blank one
// until something loads, and a download never loads anything — which is the
// state the control watches for, so the tests need it to be true here too.
const BLANK = { URL: "about:blank" } as Document;
beforeEach(() => {
  Object.defineProperty(HTMLIFrameElement.prototype, "contentDocument", {
    configurable: true,
    get: () => BLANK,
  });
});

afterEach(() => {
  for (const frame of frames()) frame.remove();
  Reflect.deleteProperty(HTMLIFrameElement.prototype, "contentDocument");
});

describe("DownloadButton", () => {
  it("is still a plain link to …/file, so the browser streams it", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    expect(link.tagName).toBe("A");
    expect(link).toHaveAttribute("href", HREF);
    expect(link).not.toHaveAttribute("download");
  });

  it("re-checks the session, then starts the download in a hidden frame — never in the console's own tab", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    // The click is taken: followed, an error answer would replace the console.
    expect(click(link)).toBe(false);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    expect(calledPaths()).toContain(SESSION_PATH);
    const [frame] = frames();
    expect(frame?.getAttribute("src")).toBe(HREF);
    expect(frame?.hidden).toBe(true);
    // Not fetched: that would buffer the file in the tab.
    expect(calledPaths().some((path) => path.startsWith(FILE_PATH))).toBe(false);
  });

  it("does not ask for the file when the session has ended, and says so", async () => {
    mockBrowse({});
    const link = await mount();
    click(link);
    const region = await notifications();
    expect(await within(region).findByRole("alert")).toHaveTextContent(
      /The browse session for media\/nightly-1 has ended/,
    );
    expect(within(region).getByRole("alert")).toHaveTextContent(/start a new browse session/i);
    expect(frames()).toHaveLength(0);
  });

  it("does not ask for the file when the session cannot be read, and shows why", async () => {
    mockBrowse({
      session: { GET: () => problemResponse(kopiurProblem("unavailable", 503, "No answer.")) },
    });
    const link = await mount();
    click(link);
    const region = await notifications();
    expect(await within(region).findByRole("alert")).toHaveTextContent("No answer.");
    expect(frames()).toHaveLength(0);
  });

  it("reports what the server said when the frame gets an error instead of a file", async () => {
    let asked = 0;
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    click(link);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    // The file read now fails; a frame that loads a document did not download.
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      file: () => {
        asked += 1;
        return problemResponse(sessionRequired(409));
      },
    });
    const [frame] = frames();
    if (frame === undefined) throw new Error("no frame");
    act(() => {
      fireEvent.load(frame);
    });
    const region = await notifications();
    expect(await within(region).findByRole("alert")).toHaveTextContent(
      "No browse session is running for media/nightly-1.",
    );
    expect(asked).toBe(1);
    // The frame is done with; it does not pile up.
    expect(frames()).toHaveLength(0);
  });

  it("notices a failed download with no load event at all, as in Firefox", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    click(link);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      file: () => problemResponse(kopiurProblem("exec-failed", 502, "The pod did not answer.")),
    });
    const [frame] = frames();
    if (frame === undefined) throw new Error("no frame");
    // Firefox fires nothing; the frame's blank document is simply gone,
    // replaced by an error page the console may not look into.
    Object.defineProperty(frame, "contentDocument", { configurable: true, get: () => null });
    const region = await notifications();
    expect(await within(region).findByRole("alert")).toHaveTextContent("The pod did not answer.");
    expect(frames()).toHaveLength(0);
  });

  it("says nothing about a download that is under way, however long it takes", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    click(link);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    // A file streaming to disk leaves the frame on its blank document.
    await act(() => new Promise((resolve) => setTimeout(resolve, 900)));
    expect(frames()).toHaveLength(1);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(calledPaths().some((path) => path.startsWith(FILE_PATH))).toBe(false);
  });

  it("says the download did not start, and to press again, when the server answers by the time it is asked", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    click(link);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    // Whatever failed has passed: asked again, the server sends the file.
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      file: () => new Response("file bytes", { status: 200 }),
    });
    const [frame] = frames();
    if (frame === undefined) throw new Error("no frame");
    act(() => {
      fireEvent.load(frame);
    });
    const region = await notifications();
    const alert = await within(region).findByRole("alert");
    expect(alert).toHaveTextContent("The download of app.log did not start.");
    expect(alert).toHaveTextContent(/press Download again/);
  });

  it("reports a failure once, though both signals arrive", async () => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    click(link);
    await waitFor(() => {
      expect(frames()).toHaveLength(1);
    });
    let asked = 0;
    mockBrowse({
      session: { GET: () => jsonResponse(SESSION) },
      file: () => {
        asked += 1;
        return problemResponse(kopiurProblem("exec-failed", 502, "The pod did not answer."));
      },
    });
    const [frame] = frames();
    if (frame === undefined) throw new Error("no frame");
    Object.defineProperty(frame, "contentDocument", { configurable: true, get: () => null });
    act(() => {
      fireEvent.load(frame);
    });
    await act(() => new Promise((resolve) => setTimeout(resolve, 700)));
    expect(asked).toBe(1);
  });

  it.each([
    ["a middle click", { button: 1 }],
    ["Ctrl", { ctrlKey: true }],
    ["Cmd", { metaKey: true }],
    ["Shift", { shiftKey: true }],
  ])("leaves %s to the browser, which opens it somewhere else", async (_what, init) => {
    mockBrowse({ session: { GET: () => jsonResponse(SESSION) } });
    const link = await mount();
    expect(click(link, init)).toBe(true);
    expect(frames()).toHaveLength(0);
  });
});
