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
 * console is untouched.
 *
 * # Knowing that it failed
 *
 * A download leaves the frame on the blank document it started with; a
 * failure replaces that document with an error page. That replacement is the
 * signal, and it is read two ways, because no one way works everywhere:
 *
 * - The frame's `load` event — which Chromium fires for the error page and
 *   Firefox does not fire at all (verified in both: a 409, a 404 and a refused
 *   connection all leave Firefox silent).
 * - **Looking**, on a short interval: once the error page is in, the frame's
 *   document is no longer the console's to read (`contentDocument` is `null`
 *   — the server forbids framing its responses, so the browser shows its own
 *   cross-origin error page), or is some other document than the blank one.
 *   This is what catches it in Firefox.
 *
 * Neither can raise a false alarm on a large download: for as long as a file
 * is streaming — minutes, if need be — the frame simply stays blank, and
 * staying blank is never reported. The frame cannot be read to learn *what*
 * went wrong, so the caller is told only that something did, and asks
 * (`apiProbe`).
 */

/** How long a frame is kept waiting for its download to start before it is tidied away. */
const FRAME_LIFETIME_MS = 10 * 60_000;

/** How often the frame is looked at for a document that is not the blank one. */
const LOOK_EVERY_MS = 250;

/** Whether the frame still holds the blank document it was created with. */
function stillBlank(frame: HTMLIFrameElement): boolean {
  try {
    const doc = frame.contentDocument;
    return doc !== null && doc.URL === "about:blank";
  } catch {
    // Reading it is refused: it is someone else's document now.
    return false;
  }
}

/**
 * Navigate a hidden frame to `href`. `onDocument` is called, once, if the
 * frame ends up showing a document — which means the server did not answer
 * with a file.
 */
export function downloadInFrame(href: string, onDocument: () => void): void {
  const frame = document.createElement("iframe");
  frame.hidden = true;
  frame.tabIndex = -1;
  frame.setAttribute("aria-hidden", "true");
  frame.title = "File download";
  let over = false;
  const done = () => {
    over = true;
    window.clearTimeout(lifetime);
    window.clearInterval(looking);
    frame.remove();
  };
  const failed = () => {
    if (over) return;
    done();
    onDocument();
  };
  // Long enough for a slow session to start streaming; removing a frame
  // before its download has begun would cancel it, after it has not.
  const lifetime = window.setTimeout(done, FRAME_LIFETIME_MS);
  const looking = window.setInterval(() => {
    if (!stillBlank(frame)) failed();
  }, LOOK_EVERY_MS);
  frame.addEventListener("load", failed);
  // Set before it is attached, so the only document it ever loads is the answer.
  frame.src = href;
  document.body.append(frame);
}
