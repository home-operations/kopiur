/**
 * Starting a file download without putting the console at stake.
 *
 * A download has to be a navigation — a `fetch` would buffer the file in the
 * tab (`DownloadButton.tsx`). But a navigation in the console's own tab bets
 * the console on the answer: when the server responds with a problem instead
 * of a file (the session ended a second ago, the file is gone), the browser
 * renders that JSON *in place of the app*, and the operator is left on a page
 * of raw text with the Back button as the only way home.
 *
 * So the navigation happens in a hidden frame. A file streams to disk exactly
 * as before — the frame never shows anything, a download is not a document.
 * An error answer becomes the frame's document instead of the tab's, and the
 * console is untouched. That a document loaded at all is the signal: a
 * download does not load one. The frame cannot be read to learn *what* went
 * wrong (the server forbids framing its responses, rightly), so the caller is
 * told only that something did, and asks (`apiProbe`).
 */

/** How long a frame is kept waiting for its download to start before it is tidied away. */
const FRAME_LIFETIME_MS = 10 * 60_000;

/**
 * Navigate a hidden frame to `href`. `onDocument` is called if the frame
 * loads a document — which means the server did not answer with a file.
 */
export function downloadInFrame(href: string, onDocument: () => void): void {
  const frame = document.createElement("iframe");
  frame.hidden = true;
  frame.tabIndex = -1;
  frame.setAttribute("aria-hidden", "true");
  frame.title = "File download";
  const done = () => {
    window.clearTimeout(timer);
    frame.remove();
  };
  // Long enough for a slow session to start streaming; removing a frame
  // before its download has begun would cancel it, after it has not.
  const timer = window.setTimeout(done, FRAME_LIFETIME_MS);
  frame.addEventListener("load", () => {
    done();
    onDocument();
  });
  // Set before it is attached, so the only document it ever loads is the answer.
  frame.src = href;
  document.body.append(frame);
}
